//! How the review page draws: head and tabs, the file list beside the diff,
//! the handoffs, and the answer bar along the bottom.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, ClickEvent, Context, ElementId, InteractiveElement, IntoElement,
    ListHorizontalSizingBehavior, ParentElement, Render, StatefulInteractiveElement, Styled,
    Window, div, px, uniform_list,
};
use pb_theme::Theme;

use super::diff::LineKind;
use super::{ReviewPage, ReviewTab};
use crate::card::{CardHost, draft_box};
use crate::components::Key;
use crate::rail::{Form, Press, buttons};
use crate::shell::{FocusTerminal, SelectNext, SelectPrevious};
use crate::skin::{tokens, typeset};
use crate::store::Step;

impl Render for ReviewPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
        let body = match self.tab {
            ReviewTab::Files => self.files(&theme, cx),
            ReviewTab::Handoffs => self.handoff_list(&theme, cx),
        };
        div()
            .id("review-page")
            .debug_selector(|| "review-page".into())
            .key_context("ReviewPage")
            .track_focus(&self.focus)
            // The shell binds ⏎ ↑ ↓; on this page they mean the page's own.
            .on_action(cx.listener(|page, _: &FocusTerminal, window, cx| page.enter(window, cx)))
            .on_action(cx.listener(|page, _: &SelectNext, _, cx| page.step_file(Step::Down, cx)))
            .on_action(cx.listener(|page, _: &SelectPrevious, _, cx| page.step_file(Step::Up, cx)))
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_ground)
            .child(self.head(&theme, cx))
            .child(div().flex_1().min_h_0().child(body))
            .children(self.bar(&theme, window, cx))
    }
}

/// A line of text that picks something when clicked.
fn choice(id: impl Into<String>, picked: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    let selector = id.clone();
    typeset(div(), pb_theme::SMALL)
        .id(ElementId::Name(id.into()))
        .debug_selector(move || selector)
        .px(px(pb_theme::SPACE_2))
        .py(px(pb_theme::SPACE_1))
        .rounded(px(pb_theme::RADIUS_1))
        .cursor_pointer()
        .text_color(if picked { theme.text_1 } else { theme.text_2 })
        .when(picked, |row| row.bg(theme.bg_raised))
        .hover(|row| row.bg(theme.bg_hover))
}

fn note(theme: &Theme, text: String) -> gpui::Div {
    typeset(div(), pb_theme::SMALL)
        .p(px(pb_theme::SPACE_3))
        .text_color(theme.text_2)
        .child(text)
}

impl ReviewPage {
    fn head(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let what = if self.phase {
            "the phase's diff"
        } else {
            "its diff"
        };
        let checks: Vec<String> = self
            .runs(cx)
            .into_iter()
            .filter(|run| run.check)
            .map(|run| {
                let outcome = run.outcome.as_deref().unwrap_or("not done");
                format!("{} {outcome}", run.key)
            })
            .collect();
        let mut tabs = div().flex().gap(px(pb_theme::SPACE_1));
        for (tab, name) in [
            (ReviewTab::Files, "Files"),
            (ReviewTab::Handoffs, "Handoffs"),
        ] {
            tabs = tabs.child(
                choice(format!("review-tab-{name}"), self.tab == tab, theme)
                    .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| page.set_tab(tab, cx)))
                    .child(name),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(pb_theme::SPACE_1))
            .p(px(pb_theme::SPACE_3))
            .border_b_1()
            .border_color(theme.line)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(pb_theme::SPACE_3))
                    .child(
                        typeset(div(), pb_theme::MONO)
                            .text_color(theme.text_1)
                            .child(self.reviewed.to_string()),
                    )
                    .child(
                        typeset(div(), pb_theme::SMALL)
                            .flex_1()
                            .text_color(theme.text_2)
                            .child(what),
                    )
                    .child(tabs)
                    .child(
                        div()
                            .id("review-close")
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(super::ReviewEvent::Close);
                            }))
                            .child(Key::new("Close").hint("⎋").theme(theme.clone())),
                    ),
            )
            .when(!checks.is_empty(), |head| {
                head.child(
                    typeset(div(), pb_theme::MONO_XS)
                        .text_color(theme.text_2)
                        .child(format!("checks: {}", checks.join(" · "))),
                )
            })
            .into_any_element()
    }

    /// The phase's runs, to pick whose diff shows.
    fn run_picker(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let mut row = div()
            .flex()
            .flex_wrap()
            .gap(px(pb_theme::SPACE_1))
            .p(px(pb_theme::SPACE_2))
            .border_b_1()
            .border_color(theme.line);
        for run in self.run_choices(cx) {
            let name = run
                .as_ref()
                .map_or_else(|| "Whole phase".to_string(), ToString::to_string);
            row = row.child(
                choice(format!("review-run-{name}"), self.picked == run, theme)
                    .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| {
                        page.pick_run(run.clone(), cx);
                    }))
                    .child(name),
            );
        }
        row.into_any_element()
    }

    fn files(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let rows = self.file_rows();
        let mut list = div()
            .id("review-files")
            .debug_selector(|| "review-files".into())
            .w(px(pb_theme::SIZE_ASK_RAIL))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p(px(pb_theme::SPACE_2))
            .border_r_1()
            .border_color(theme.line);
        let listed = !rows.is_empty();
        for file in rows {
            let counts = file.counts.map_or_else(
                || "binary".to_string(),
                |(added, removed)| format!("+{added} −{removed}"),
            );
            let path = file.path.clone();
            list = list.child(
                choice(format!("review-file-{}", file.path), file.picked, theme)
                    .flex()
                    .items_center()
                    .gap(px(pb_theme::SPACE_2))
                    .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| {
                        page.pick_file(path.clone(), cx);
                    }))
                    .child(
                        typeset(div(), pb_theme::MONO_XS)
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(file.path.clone()),
                    )
                    .children(
                        file.kind
                            .map(|kind| div().text_color(theme.text_3).child(kind)),
                    )
                    .child(typeset(div(), pb_theme::MONO_XS).child(counts)),
            );
        }
        let pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .when(self.cut(), |pane| {
                pane.child(
                    typeset(div(), pb_theme::SMALL_STRONG)
                        .debug_selector(|| "review-cut".into())
                        .px(px(pb_theme::SPACE_3))
                        .py(px(pb_theme::SPACE_1))
                        .border_b_1()
                        .border_color(theme.line)
                        .text_color(theme.text_1)
                        .child("This diff stopped at the daemon's size cap."),
                )
            })
            .child(match self.diff_note() {
                Some(text) => note(theme, text).into_any_element(),
                None => self.diff_lines(theme, cx),
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .when(self.phase, |body| body.child(self.run_picker(theme, cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(listed, |body| body.child(list))
                    .child(pane),
            )
            .into_any_element()
    }

    /// The picked file's lines, only those in view built.
    fn diff_lines(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = theme.clone();
        uniform_list(
            "review-diff",
            self.lines.len(),
            cx.processor(move |page, range: std::ops::Range<usize>, _, _| {
                page.lines[range]
                    .iter()
                    .map(|(kind, line)| {
                        let (ink, ground) = match kind {
                            LineKind::Added => (theme.text_1, Some(theme.diff_add_bg)),
                            LineKind::Removed => (theme.text_1, Some(theme.diff_del_bg)),
                            LineKind::Context => (theme.text_2, None),
                            LineKind::Hunk | LineKind::Meta => (theme.text_3, None),
                        };
                        typeset(div(), pb_theme::MONO)
                            .w_full()
                            .px(px(pb_theme::SPACE_3))
                            .whitespace_nowrap()
                            .text_color(ink)
                            .when_some(ground, |row, ground| row.bg(ground))
                            // An empty line keeps its height.
                            .child(if line.is_empty() {
                                " ".into()
                            } else {
                                line.clone()
                            })
                    })
                    .collect()
            }),
        )
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(Some(self.widest))
        .track_scroll(&self.scroll)
        .flex_1()
        .into_any_element()
    }

    fn handoff_list(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let mut list = div()
            .id("review-handoffs")
            .size_full()
            .overflow_y_scroll()
            .p(px(pb_theme::SPACE_3));
        for row in self.handoff_rows(cx) {
            let run = row.key.clone();
            let fold = if row.open { "▾" } else { "▸" };
            list = list.child(
                choice(format!("review-handoff-{}", row.key), row.open, theme)
                    .flex()
                    .gap(px(pb_theme::SPACE_2))
                    .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| {
                        page.toggle(run.clone(), cx);
                    }))
                    .child(fold)
                    .child(
                        typeset(div(), pb_theme::MONO_XS)
                            .flex_1()
                            .child(row.key.to_string()),
                    )
                    .children(row.outcome.clone()),
            );
            if row.open {
                let text = row.text.or(row.note).unwrap_or_default();
                list = list.child(
                    typeset(div(), pb_theme::MONO)
                        .p(px(pb_theme::SPACE_3))
                        .text_color(theme.text_1)
                        .child(text),
                );
            }
        }
        list.into_any_element()
    }

    /// Approve, Changes and Changes fresh with their note, on every tab while
    /// the review ask is open; the daemon's refusal brings it back with why.
    fn bar(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let ask = self.ask.clone()?;
        let said = self.said.clone().or_else(|| {
            let answering = self.answering.read(cx);
            answering.refusal(ask.id).map(|refusal| refusal.why.clone())
        });
        let draft = self.draft(cx);
        let mut keys = div().flex().gap(px(pb_theme::SPACE_2));
        // The card's keys, less the one that opens this page.
        let answers = buttons(&ask, &Form::Main)
            .into_iter()
            .filter(|key| key.press != Press::Letter('o'));
        for (at, spec) in answers.enumerate() {
            let press = spec.press;
            let selector = format!("review-key-{}", spec.label);
            let hint = if press == Press::Letter('f') {
                "⌥⏎".to_string()
            } else {
                spec.hint
            };
            keys = keys.child(
                div()
                    .id(ElementId::Name(format!("review-button-{at}").into()))
                    .debug_selector(|| selector)
                    .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| page.press(press, cx)))
                    .child(
                        Key::new(spec.label)
                            .hint(hint)
                            .filled(at == 0)
                            .theme(theme.clone()),
                    ),
            );
        }
        Some(
            div()
                .debug_selector(|| "review-bar".into())
                .flex()
                .flex_col()
                .gap(px(pb_theme::SPACE_2))
                .p(px(pb_theme::SPACE_3))
                .border_t_1()
                .border_color(theme.line)
                .bg(theme.bg_panel)
                .children(said.map(|said| {
                    typeset(div(), pb_theme::SMALL)
                        .debug_selector(|| "review-said".into())
                        .text_color(theme.failed)
                        .child(said)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(pb_theme::SPACE_3))
                        .child(div().flex_1().min_w_0().child(draft_box(
                            "review",
                            &draft,
                            &self.draft_focus,
                            theme,
                            window,
                            cx,
                        )))
                        .child(keys),
                )
                .into_any_element(),
        )
    }
}
