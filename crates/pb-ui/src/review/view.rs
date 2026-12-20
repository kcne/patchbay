//! How the review page draws: head and tabs, the file list beside the diff
//! with its comments, the handoffs, and the answer bar along the bottom.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, InteractiveElement, IntoElement,
    ListHorizontalSizingBehavior, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px, uniform_list,
};
use pb_proto::AskKind;
use pb_theme::Theme;

use super::comments::{Anchor, slug};
use super::diff::{LineKind, Side};
use super::{ReviewPage, ReviewTab};
use crate::card::{CardHost, draft_box};
use crate::components::Key;
use crate::rail::{Press, buttons, takes_text};
use crate::shell::{FocusTerminal, SelectNext, SelectPrevious};
use crate::skin::{tokens, typeset};
use crate::store::Step;

impl Render for ReviewPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
        let body = match self.tab {
            ReviewTab::Files => self.files(&theme, window, cx),
            ReviewTab::Handoffs => self.handoff_list(&theme, cx),
            ReviewTab::Session => self.session_tab(&theme, cx),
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
            .children(self.comment_list(&theme, cx))
            .children(self.bar(&theme, window, cx))
    }
}

/// A row of the diff pane.
enum Row {
    /// The file's line of this index.
    Line(usize),
    /// One line of a comment, under the line it is on.
    Comment {
        anchor: Anchor,
        text: SharedString,
        first: bool,
    },
}

/// What a comment row draws beyond its text, in diff characters (MONO, about
/// 6.6 px each): `discard` with its gap (about 50 px) and twice the wider
/// padding (24 px), rounded up.
const COMMENT_EXTRA: usize = 12;

/// How wide a row is, in characters, so the widest one sizes the list.
fn row_width(row: &Row, lines: &[(LineKind, SharedString)]) -> usize {
    match row {
        Row::Line(at) => lines.get(*at).map_or(0, |(_, line)| line.chars().count()),
        Row::Comment { text, .. } => text.chars().count() + COMMENT_EXTRA,
    }
}

fn counted(comments: usize) -> String {
    let word = if comments == 1 { "comment" } else { "comments" };
    format!("{comments} {word}")
}

fn discard_key(
    name: String,
    anchor: Anchor,
    theme: &Theme,
    cx: &mut Context<'_, ReviewPage>,
) -> AnyElement {
    let selector = name.clone();
    typeset(div(), pb_theme::MONO_XS)
        .id(ElementId::Name(name.into()))
        .debug_selector(move || selector)
        .cursor_pointer()
        .text_color(theme.text_2)
        .hover(|key| key.text_color(theme.text_1))
        .on_click(cx.listener(move |page, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            page.discard(&anchor, window, cx);
        }))
        .child("discard")
        .into_any_element()
}

/// A line of a comment; a click types on in it.
fn comment_row(
    anchor: &Anchor,
    text: SharedString,
    first: bool,
    theme: &Theme,
    cx: &mut Context<'_, ReviewPage>,
) -> AnyElement {
    let name = format!("review-comment-{}", anchor.slug());
    let selector = name.clone();
    let (side, line) = (anchor.side, anchor.line);
    // Discard comes first: the row's end can be off to the side.
    let discard = first.then(|| {
        let name = format!("review-discard-{}", anchor.slug());
        discard_key(name, anchor.clone(), theme, cx)
    });
    typeset(div(), pb_theme::MONO)
        .id(ElementId::Name(name.into()))
        .debug_selector(move || selector)
        .w_full()
        .flex()
        .gap(px(pb_theme::SPACE_2))
        .px(px(pb_theme::SPACE_6))
        .whitespace_nowrap()
        .bg(theme.bg_raised)
        .text_color(theme.text_1)
        .cursor_pointer()
        .on_click(cx.listener(move |page, _: &ClickEvent, window, cx| {
            page.comment_on(side, line, window, cx);
        }))
        .children(discard)
        .child(text)
        .into_any_element()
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
        let diff = if self.phase {
            "the phase's diff"
        } else {
            "its diff"
        };
        let what = match self.ask.as_ref().and_then(|ask| ask.why.as_deref()) {
            Some(why) => format!("{diff} · {why}"),
            None => diff.to_string(),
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
        // A `next` ask has a Close of its own, which closes the patch.
        let close = match &self.ask {
            Some(ask) if ask.kind == AskKind::Next => "Close review",
            _ => "Close",
        };
        let mut tabs = div().flex().gap(px(pb_theme::SPACE_1));
        for (tab, name) in [
            (ReviewTab::Files, "Files"),
            (ReviewTab::Handoffs, "Handoffs"),
            (ReviewTab::Session, "Session"),
        ] {
            tabs = tabs.child(
                choice(format!("review-tab-{name}"), self.tab == tab, theme)
                    .on_click(cx.listener(move |page, _: &ClickEvent, window, cx| {
                        page.set_tab(tab, window, cx);
                    }))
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
                            .child(Key::new(close).hint("⎋").theme(theme.clone())),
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

    fn files(&self, theme: &Theme, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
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
            })
            .children(self.comment_field(theme, window, cx));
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

    /// The picked file's lines, each followed by its comment.
    fn rows(&self, cx: &App) -> Vec<Row> {
        let comments = self.comments(cx);
        let here: HashMap<(Side, u32), (&Anchor, &String)> = comments
            .into_iter()
            .flatten()
            .filter(|(anchor, _)| {
                self.file.as_ref() == Some(&anchor.file) && anchor.diff == self.picked
            })
            .map(|(anchor, text)| ((anchor.side, anchor.line), (anchor, text)))
            .collect();
        let mut rows = Vec::with_capacity(self.lines.len());
        for at in 0..self.lines.len() {
            rows.push(Row::Line(at));
            let number = self.numbers.get(at).copied().flatten();
            if let Some((anchor, text)) = number.and_then(|number| here.get(&number)) {
                // A pasted comment can have lines of its own.
                for (nth, line) in text.split('\n').enumerate() {
                    rows.push(Row::Comment {
                        anchor: (*anchor).clone(),
                        text: line.to_string().into(),
                        first: nth == 0,
                    });
                }
            }
        }
        rows
    }

    /// The rows of the diff, only those in view built. They are all one line
    /// high, which is what the list asks for.
    fn diff_lines(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = theme.clone();
        let rows = self.rows(cx);
        let widest = rows
            .iter()
            .enumerate()
            .max_by_key(|(_, row)| row_width(row, &self.lines))
            .map_or(0, |(at, _)| at);
        uniform_list(
            "review-diff",
            rows.len(),
            cx.processor(move |page, range: std::ops::Range<usize>, _, cx| {
                rows[range]
                    .iter()
                    .map(|row| match row {
                        Row::Line(at) => page.line_row(*at, &theme, cx),
                        Row::Comment {
                            anchor,
                            text,
                            first,
                        } => comment_row(anchor, text.clone(), *first, &theme, cx),
                    })
                    .collect()
            }),
        )
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(Some(widest))
        .track_scroll(&self.scroll)
        .flex_1()
        .into_any_element()
    }

    fn line_row(&self, at: usize, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        // A reply can land between the frame and the list asking for its rows.
        let Some((kind, line)) = self.lines.get(at) else {
            return div().into_any_element();
        };
        let (ink, ground) = match kind {
            LineKind::Added => (theme.text_1, Some(theme.diff_add_bg)),
            LineKind::Removed => (theme.text_1, Some(theme.diff_del_bg)),
            LineKind::Context => (theme.text_2, None),
            LineKind::Hunk | LineKind::Meta => (theme.text_3, None),
        };
        let row = typeset(div(), pb_theme::MONO)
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
            });
        let Some((side, number)) = self.numbers.get(at).copied().flatten() else {
            return row.into_any_element();
        };
        let name = format!("review-line-{}", slug(side, number));
        let selector = name.clone();
        row.id(ElementId::Name(name.into()))
            .debug_selector(move || selector)
            .cursor_pointer()
            .on_click(cx.listener(move |page, _: &ClickEvent, window, cx| {
                page.comment_on(side, number, window, cx);
            }))
            .into_any_element()
    }

    /// The field of the comment being typed, under the diff so scrolling the
    /// lines never takes it away.
    fn comment_field(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let anchor = self.editing.as_ref()?;
        let text = self
            .comments(cx)
            .and_then(|comments| comments.get(anchor))
            .cloned()
            .unwrap_or_default();
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(pb_theme::SPACE_2))
                .p(px(pb_theme::SPACE_2))
                .border_t_1()
                .border_color(theme.line)
                .child(
                    typeset(div(), pb_theme::MONO_XS)
                        .text_color(theme.text_2)
                        .child(anchor.heading()),
                )
                .child(div().flex_1().min_w_0().child(draft_box(
                    "review-comment",
                    &text,
                    &self.comment_focus,
                    theme,
                    window,
                    cx,
                )))
                .into_any_element(),
        )
    }

    /// The comments apart from their lines: those the ask closed over, kept
    /// until discarded, or all the pending ones.
    fn comment_list(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let listed = self.list(cx);
        if listed.is_empty() {
            return None;
        }
        let (name, state) = if self.ask.is_some() {
            ("listed", "pending")
        } else {
            ("unsent", "not sent")
        };
        let mut list = div()
            .id("review-comments")
            .debug_selector(move || format!("review-{name}"))
            .flex_none()
            .max_h(px(pb_theme::SIZE_CODE_BOX))
            .overflow_y_scroll()
            .p(px(pb_theme::SPACE_3))
            .border_t_1()
            .border_color(theme.line)
            .bg(theme.bg_panel)
            .child(
                typeset(div(), pb_theme::SMALL_STRONG)
                    .text_color(theme.text_1)
                    .child(format!("{} {state}", counted(listed.len()))),
            );
        for (anchor, text) in listed {
            let heading = anchor.heading();
            let selector = format!("review-discard-{name}-{}", anchor.slug());
            list = list.child(
                div()
                    .flex()
                    .gap(px(pb_theme::SPACE_2))
                    .child(
                        typeset(div(), pb_theme::MONO_XS)
                            .text_color(theme.text_2)
                            .child(heading),
                    )
                    .child(
                        typeset(div(), pb_theme::SMALL)
                            .flex_1()
                            .min_w_0()
                            .text_color(theme.text_1)
                            .child(text),
                    )
                    .child(discard_key(selector, anchor, theme, cx)),
            );
        }
        Some(list.into_any_element())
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

    /// The Session tab: the reviewed run's terminal, to ask the agent
    /// something before answering. A run with no terminal to type into says so.
    fn session_tab(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let headless = self.headless(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .when_some(self.session.clone(), |tab, pane| {
                tab.child(div().flex_1().min_h_0().child(pane))
            })
            .when(headless, |tab| {
                tab.child(
                    session_note(theme)
                        .debug_selector(|| "review-session-headless".into())
                        .child("This run is headless: asking the agent needs an interactive step."),
                )
            })
            .when(self.session.is_none(), |tab| {
                tab.child(
                    session_note(theme)
                        .debug_selector(|| "review-session-none".into())
                        .child("This run has no terminal yet."),
                )
            })
            .into_any_element()
    }

    /// Stands where the answers do while the agent answers a question. A way
    /// out is there too: a stop that changes nothing the app is told would
    /// leave the answers away for good.
    fn waiting_line(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(pb_theme::SPACE_3))
            .child(
                typeset(div(), pb_theme::SMALL)
                    .debug_selector(|| "review-waiting".into())
                    .text_color(theme.text_2)
                    .child("The agent is answering. Approve and Changes wait for its next stop."),
            )
            .child(
                div()
                    .id("review-stop-waiting")
                    .debug_selector(|| "review-stop-waiting".into())
                    .on_click(cx.listener(|page, _: &ClickEvent, _, cx| {
                        if let Some(ask) = page.ask.as_ref().map(|ask| ask.id) {
                            page.answering
                                .update(cx, |answering, _| answering.stop_waiting(ask));
                        }
                        page.refetch(cx);
                        cx.notify();
                    }))
                    .child(Key::new("Review now").theme(theme.clone())),
            )
            .into_any_element()
    }

    /// The ask's answers with their note, on every tab while it is open: a
    /// review's, or a phase end's. The daemon's refusal brings it back with why.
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
        let pending = self.pending(cx);
        let waiting = self.waiting(cx);
        let mut keys = div().flex().flex_wrap().gap(px(pb_theme::SPACE_2));
        // The card's keys, less the one that opens this page.
        let answers = buttons(&ask, &self.form)
            .into_iter()
            .filter(|key| key.press != Press::Letter('o'));
        for (at, spec) in answers.enumerate() {
            let press = spec.press;
            let selector = format!("review-key-{}", spec.label);
            let fresh = ask.kind == AskKind::Review && press == Press::Letter('f');
            let hint = if fresh {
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
                        .when(pending > 0, |row| {
                            row.child(
                                typeset(div(), pb_theme::SMALL_STRONG)
                                    .id("review-count")
                                    .debug_selector(|| "review-count".into())
                                    .cursor_pointer()
                                    .on_click(cx.listener(|page, _: &ClickEvent, _, cx| {
                                        page.listed = !page.listed;
                                        cx.notify();
                                    }))
                                    .text_color(theme.text_1)
                                    .child(counted(pending)),
                            )
                        })
                        .child(div().flex_1().min_w_0().when(
                            takes_text(&ask, &self.form),
                            |field| {
                                field.child(draft_box(
                                    "review",
                                    &draft,
                                    &self.draft_focus,
                                    theme,
                                    window,
                                    cx,
                                ))
                            },
                        ))
                        .child(if waiting {
                            self.waiting_line(theme, cx)
                        } else {
                            keys.into_any_element()
                        }),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_row_is_wider_than_its_text() {
        let lines = vec![(LineKind::Added, SharedString::from("x".repeat(40)))];
        let comment = Row::Comment {
            anchor: Anchor {
                file: "a.rs".into(),
                line: 1,
                side: Side::New,
                diff: None,
            },
            text: "y".repeat(35).into(),
            first: true,
        };

        assert!(row_width(&comment, &lines) > row_width(&Row::Line(0), &lines));
    }
}

/// A line in the middle of the Session tab, for a run it can't show typing into.
fn session_note(theme: &Theme) -> gpui::Div {
    typeset(div(), pb_theme::SMALL)
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .p(px(pb_theme::SPACE_3))
        .text_color(theme.text_3)
}
