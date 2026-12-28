//! ⌘P: finds a patch, open or closed, by title, branch or issue number.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Window, div, px, relative,
};
use gpui_component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use pb_proto::{PatchId, PatchSummary};

use crate::skin::{tokens, typeset};
use crate::store::Store;
use crate::tree::{repo_name, search, title};

pub(crate) enum SearchEvent {
    Open(PatchId),
    Close,
}

pub(crate) struct SearchLayer {
    store: Entity<Store>,
    input: Entity<InputState>,
    /// The row ⏎ opens.
    at: usize,
    /// Where the focus was before.
    pub(crate) back_to: Option<FocusHandle>,
}

impl EventEmitter<SearchEvent> for SearchLayer {}

impl Focusable for SearchLayer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl SearchLayer {
    pub(crate) fn new(
        store: Entity<Store>,
        back_to: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Title, branch or issue number"));
        cx.subscribe(&input, |layer, _, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => layer.open_at(layer.at, cx),
            InputEvent::Change => {
                layer.at = 0;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        Self {
            store,
            input,
            at: 0,
            back_to,
        }
    }

    fn found(&self, cx: &App) -> Vec<PatchSummary> {
        let store = self.store.read(cx);
        let query = self.input.read(cx).value();
        search(&store.patches, &store.tree, &query)
            .into_iter()
            .cloned()
            .collect()
    }

    fn open_at(&mut self, at: usize, cx: &mut Context<'_, Self>) {
        if let Some(patch) = self.found(cx).get(at) {
            cx.emit(SearchEvent::Open(patch.id));
        }
    }

    fn move_by(&mut self, by: isize, cx: &mut Context<'_, Self>) {
        let last = self.found(cx).len().saturating_sub(1);
        self.at = self.at.saturating_add_signed(by).min(last);
        cx.notify();
    }
}

impl Render for SearchLayer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = tokens(cx);
        let at = self.at;
        let rows: Vec<_> = self
            .found(cx)
            .into_iter()
            .enumerate()
            .map(|(row, patch)| {
                let selector = format!("found-{}", patch.name);
                let hover = theme.bg_hover;
                typeset(div(), pb_theme::BODY)
                    .id(("found", row))
                    .debug_selector(|| selector)
                    .flex()
                    .items_center()
                    .gap(px(pb_theme::SPACE_2))
                    .px(px(pb_theme::SPACE_2))
                    .py(px(pb_theme::SPACE_1))
                    .rounded(px(pb_theme::RADIUS_1))
                    .when(row == at, |line| line.bg(theme.bg_selected))
                    .hover(|line| line.bg(hover))
                    .on_click(cx.listener(move |layer, _, _, cx| layer.open_at(row, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.text_1)
                            .child(title(&patch).to_string()),
                    )
                    .child(
                        typeset(div(), pb_theme::MONO_XS)
                            .flex_none()
                            .text_color(theme.text_3)
                            .child(format!("{} · {}", repo_name(&patch.repo), patch.branch)),
                    )
            })
            .collect();
        let panel = div()
            .id("search-panel")
            .debug_selector(|| "patch-search".to_string())
            // A click inside the panel is not a click outside it.
            .on_click(|_: &ClickEvent, _, cx| cx.stop_propagation())
            .occlude()
            .w(px(pb_theme::SIZE_PATCH_LIST + pb_theme::SIZE_ASK_RAIL))
            .max_w(relative(0.9))
            .max_h(relative(0.7))
            .p(px(pb_theme::SPACE_2))
            .flex()
            .flex_col()
            .gap(px(pb_theme::SPACE_2))
            .rounded(px(pb_theme::RADIUS_2))
            .border_1()
            .border_color(theme.line_strong)
            .bg(theme.bg_panel)
            .child(Input::new(&self.input))
            .child(
                div()
                    .id("search-rows")
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .children(rows),
            );
        div()
            .id("search")
            .key_context("PatchSearch")
            .capture_action(cx.listener(|layer, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                layer.move_by(-1, cx);
            }))
            .capture_action(cx.listener(|layer, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                layer.move_by(1, cx);
            }))
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(SearchEvent::Close)))
            .occlude()
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SearchEvent::Close)))
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_start()
            .justify_center()
            .pt(px(pb_theme::SIZE_TITLE_BAR))
            .child(panel)
    }
}
