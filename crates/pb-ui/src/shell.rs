//! The window: renders any layout tree, with the store behind the panels.

use std::sync::mpsc::Receiver;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window, actions, div,
    px,
};
use gpui_component::resizable::{h_resizable, resizable_panel, v_resizable};
use pb_theme::Theme;

use crate::components::{GroupHead, PatchRow, TitleBar};
use crate::layout::{Background, Node, Panel, Size, Slot, instrument};
use crate::skin::{tokens, typeset};
use crate::store::{Heard, Step, Store};

actions!(patchbay, [SelectNext, SelectPrevious]);

/// Keys that work without a mouse.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::KeyBinding::new("down", SelectNext, Some("Shell")),
        gpui::KeyBinding::new("up", SelectPrevious, Some("Shell")),
    ]);
}

pub struct Shell {
    store: Entity<Store>,
    tree: Node,
    focus: FocusHandle,
}

impl Shell {
    pub fn new(cx: &mut Context<'_, Self>, heard: Receiver<Heard>) -> Self {
        let store = cx.new(|_| Store::default());
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        // The link thread is not gpui's: poll its channel on the foreground executor.
        cx.spawn(async move |this, cx| {
            loop {
                while let Ok(item) = heard.try_recv() {
                    let applied = this.update(cx, |shell, cx| {
                        shell.store.update(cx, |store, cx| {
                            store.hear(item);
                            cx.notify();
                        });
                    });
                    if applied.is_err() {
                        return;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
        })
        .detach();
        Self {
            store,
            tree: instrument(),
            focus: cx.focus_handle(),
        }
    }

    fn step(&mut self, step: Step, cx: &mut Context<'_, Self>) {
        self.store.update(cx, |store, cx| {
            store.move_pick(step);
            cx.notify();
        });
    }

    fn node(&self, node: &Node, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        match node {
            Node::Block(panel) => self.panel(*panel, theme, cx),
            Node::Row(slots) => self.slots(slots, true, theme, cx),
            Node::Column(slots) => self.slots(slots, false, theme, cx),
        }
    }

    fn slots(
        &self,
        slots: &[Slot],
        row: bool,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let id = format!("slots-{}", slots.len());
        if slots.iter().any(|slot| slot.resizable) {
            let mut group = if row {
                h_resizable(id)
            } else {
                v_resizable(id)
            };
            for slot in slots {
                let mut panel = resizable_panel();
                if let Size::Px(px_size) = slot.size {
                    panel = panel.size(px(px_size));
                }
                if slot.min.is_some() || slot.max.is_some() {
                    let min = px(slot.min.unwrap_or(0.0));
                    let max = px(slot.max.unwrap_or(f32::MAX / 4.0));
                    panel = panel.size_range(min..max);
                }
                group = group.child(panel.child(self.slot(slot, theme, cx)));
            }
            return group.into_any_element();
        }
        let mut flex = div().size_full().flex();
        if !row {
            flex = flex.flex_col();
        }
        for slot in slots {
            let cell = self.slot(slot, theme, cx);
            flex = flex.child(match slot.size {
                Size::Px(size) if row => div().w(px(size)).h_full().flex_none().child(cell),
                Size::Px(size) => div().h(px(size)).w_full().flex_none().child(cell),
                Size::Weight(weight) => div()
                    .flex_grow(weight)
                    .flex_basis(px(0.0))
                    .min_w(px(0.0))
                    .size_full()
                    .child(cell),
            });
        }
        flex.into_any_element()
    }

    fn slot(&self, slot: &Slot, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let ground = match slot.background {
            Background::Ground => theme.bg_ground,
            Background::Panel => theme.bg_panel,
            Background::Well => theme.bg_well,
        };
        div()
            .size_full()
            .bg(ground)
            .child(self.node(&slot.node, theme, cx))
            .into_any_element()
    }

    fn panel(&self, panel: Panel, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let store = self.store.read(cx);
        match panel {
            Panel::TitleBar => {
                TitleBar::new(store.counts(), store.repo_label(), store.link.clone())
                    .theme(theme.clone())
                    .into_any_element()
            }
            Panel::PatchList => {
                let mut list = div()
                    .id("patch-list")
                    .size_full()
                    .overflow_y_scroll()
                    .py(px(pb_theme::SPACE_2));
                for group in store.groups() {
                    list = list.child(
                        GroupHead::new(group.kind, group.patches.len()).theme(theme.clone()),
                    );
                    for patch in &group.patches {
                        list = list.child(
                            PatchRow::new(patch, group.kind)
                                .picked(store.pick == Some(patch.id))
                                .theme(theme.clone()),
                        );
                    }
                }
                list.into_any_element()
            }
            Panel::PatchPage => empty(theme, "Pick a patch to see it here."),
            Panel::AskRail => empty(theme, "Nothing is asking for you."),
        }
    }
}

fn empty(theme: &Theme, text: &str) -> AnyElement {
    typeset(div(), pb_theme::SMALL)
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.text_3)
        .child(text.to_string())
        .into_any_element()
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = tokens(cx);
        let tree = self.tree.clone();
        div()
            .key_context("Shell")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(Step::Down, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(Step::Up, cx)))
            .size_full()
            .bg(theme.bg_ground)
            .child(self.node(&tree, &theme, cx))
    }
}
