//! The small dialog a menu item opens when it needs more: a line of text, a
//! choice, or both. ⏎ takes the first choice (⌘⏎ in a guarded one), Esc leaves.

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px, relative,
};
use gpui_component::input::{Escape, Input, InputEvent, InputState};
use pb_proto::{Cleanup, PatchId, Resolution, StepId};

use crate::components::Key;
use crate::skin::{tokens, typeset};

/// What picking a choice does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Choice {
    FollowUp,
    Rerun {
        from_start: bool,
    },
    GoTo(StepId),
    Close(Resolution, Cleanup),
    /// The person said the workdir may go.
    CloseAndDelete(Resolution),
    /// The person said it may go with its unfinished work.
    DeleteAnyway(Resolution),
    Dismiss,
}

pub(crate) enum SheetEvent {
    /// A choice, with what was typed.
    Chose(Choice, String),
    Cancel,
}

pub(crate) struct Sheet {
    pub(crate) title: String,
    pub(crate) body: Option<String>,
    input: Option<Entity<InputState>>,
    choices: Vec<(String, Choice)>,
    /// The patch the choice acts on; none for About.
    pub(crate) patch: Option<PatchId>,
    /// ⏎ alone does nothing: the dialog opened by itself, over someone typing.
    guarded: bool,
    focus: FocusHandle,
}

impl EventEmitter<SheetEvent> for Sheet {}

impl Focusable for Sheet {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.input {
            Some(input) => input.read(cx).focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl Sheet {
    pub(crate) fn new(
        title: impl Into<String>,
        patch: Option<PatchId>,
        choices: Vec<(String, Choice)>,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        Self {
            title: title.into(),
            body: None,
            input: None,
            choices,
            patch,
            guarded: false,
            focus: cx.focus_handle(),
        }
    }

    pub(crate) fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// The first choice takes ⌘⏎ or a click, never ⏎ alone.
    pub(crate) fn guarded(mut self) -> Self {
        self.guarded = true;
        self
    }

    /// Says why the choice did nothing; what was typed stays.
    pub(crate) fn say(&mut self, why: impl Into<String>, cx: &mut Context<'_, Self>) {
        self.body = Some(why.into());
        cx.notify();
    }

    /// Adds a line to type in; ⏎ there takes the first choice.
    pub(crate) fn input(
        mut self,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        cx.subscribe(&input, |sheet, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                sheet.choose(0, cx);
            }
        })
        .detach();
        self.input = Some(input);
        self
    }

    /// Puts `text` in the line, as if typed.
    pub(crate) fn type_in(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(input) = &self.input {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    fn choose(&mut self, at: usize, cx: &mut Context<'_, Self>) {
        let Some((_, choice)) = self.choices.get(at) else {
            return;
        };
        let text = self
            .input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_string())
            .unwrap_or_default();
        cx.emit(SheetEvent::Chose(choice.clone(), text));
    }
}

impl Render for Sheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = tokens(cx);
        let keys = self.choices.iter().enumerate().map(|(at, (label, _))| {
            div()
                .id(("sheet-choice", at))
                .on_click(cx.listener(move |sheet, _, _, cx| sheet.choose(at, cx)))
                .child(if self.guarded && at == 0 {
                    Key::new(label.clone()).hint("⌘⏎").theme(theme.clone())
                } else {
                    Key::new(label.clone()).filled(at == 0).theme(theme.clone())
                })
        });
        let keys: Vec<AnyElement> = keys.map(IntoElement::into_any_element).collect();
        let panel = div()
            .id("sheet-panel")
            .debug_selector(|| "sheet".to_string())
            // A click inside the panel is not a click outside it.
            .on_click(|_: &ClickEvent, _, cx| cx.stop_propagation())
            .occlude()
            .w(px(pb_theme::SIZE_PATCH_LIST + pb_theme::SIZE_ASK_RAIL))
            .max_w(relative(0.9))
            .p(px(pb_theme::SPACE_3))
            .flex()
            .flex_col()
            .gap(px(pb_theme::SPACE_3))
            .rounded(px(pb_theme::RADIUS_2))
            .border_1()
            .border_color(theme.line_strong)
            .bg(theme.bg_panel)
            .child(
                typeset(div(), pb_theme::LABEL)
                    .text_color(theme.text_1)
                    .child(self.title.clone()),
            )
            .children(self.body.clone().map(|body| {
                typeset(div(), pb_theme::SMALL)
                    .text_color(theme.text_2)
                    .child(body)
            }))
            .children(self.input.as_ref().map(Input::new))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(pb_theme::SPACE_2))
                    .children(keys),
            );
        div()
            .id("sheet")
            .key_context("Sheet")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(SheetEvent::Cancel)))
            .on_key_down(cx.listener(|sheet, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => cx.emit(SheetEvent::Cancel),
                    "enter" if sheet.guarded && !event.keystroke.modifiers.platform => {}
                    "enter" if sheet.input.is_none() => sheet.choose(0, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .occlude()
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SheetEvent::Cancel)))
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(panel)
    }
}
