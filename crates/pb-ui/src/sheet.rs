//! The small dialog a menu item opens when it needs more: a line of text, a
//! choice, or both. ⏎ takes the first choice (⌘⏎ in a guarded one), Esc leaves.

use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::input::{Escape, Input, InputEvent, InputState};
use pb_proto::{Cleanup, PatchId, Resolution, StepId, WorkflowEntry, WorkflowSource};
use pb_theme::Theme;

use crate::components::{Key, Led, Tone};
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

/// Who does the next phase: a session, or one of the repo's workflows.
struct Drivers {
    repo: String,
    /// As last listed; empty until the daemon answers.
    workflows: Vec<WorkflowEntry>,
    /// The daemon has listed them.
    heard: bool,
    /// Why they couldn't be listed.
    unlisted: Option<String>,
    /// The picked workflow's id; none is a session.
    picked: Option<String>,
}

impl Drivers {
    fn usable(&self, id: &str) -> Option<&WorkflowEntry> {
        self.workflows
            .iter()
            .find(|one| one.id == id && one.error.is_none())
    }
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
    drivers: Option<Drivers>,
    /// Paints with this instead of the one showing; the gallery shows both.
    pub(crate) theme: Option<Theme>,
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
            drivers: None,
            theme: None,
            focus: cx.focus_handle(),
        }
    }

    pub(crate) fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Adds the choice of a session or one of `repo`'s workflows.
    pub(crate) fn drivers(mut self, repo: impl Into<String>) -> Self {
        self.drivers = Some(Drivers {
            repo: repo.into(),
            workflows: Vec::new(),
            heard: false,
            unlisted: None,
            picked: None,
        });
        self
    }

    /// The repo whose workflows this dialog offers.
    pub(crate) fn repo(&self) -> Option<&str> {
        self.drivers.as_ref().map(|drivers| drivers.repo.as_str())
    }

    /// The daemon's reply to a `workflow.list`; another repo's is dropped.
    pub(crate) fn listed(
        &mut self,
        repo: &str,
        result: Result<Vec<WorkflowEntry>, String>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(drivers) = self.drivers.as_mut().filter(|one| one.repo == repo) else {
            return;
        };
        match result {
            Ok(workflows) => {
                drivers.workflows = workflows;
                drivers.heard = true;
                drivers.unlisted = None;
            }
            Err(why) => drivers.unlisted = Some(why),
        }
        cx.notify();
    }

    /// The picked workflow; none is a session.
    pub(crate) fn workflow(&self) -> Option<WorkflowSource> {
        let drivers = self.drivers.as_ref()?;
        let one = drivers.usable(drivers.picked.as_ref()?)?;
        Some(one.source.clone())
    }

    /// The picked workflow's id; none is a session.
    pub(crate) fn picked(&self) -> Option<&str> {
        self.drivers.as_ref()?.picked.as_deref()
    }

    /// Picks again what a refused follow-up had picked.
    pub(crate) fn restore(&mut self, id: String) {
        if let Some(drivers) = &mut self.drivers {
            drivers.picked = Some(id);
        }
    }

    fn pick(&mut self, id: Option<String>, cx: &mut Context<'_, Self>) {
        if let Some(drivers) = &mut self.drivers
            && id.as_ref().is_none_or(|id| drivers.usable(id).is_some())
        {
            drivers.picked = id;
            cx.notify();
        }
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
        // A picked workflow that can't be sent must not become a session.
        let unsendable = self.drivers.as_ref().and_then(|drivers| {
            let picked = drivers.picked.as_ref()?;
            if drivers.usable(picked).is_some() {
                None
            } else if drivers.heard {
                Some(format!("{picked} can't be used any more. Pick a driver."))
            } else if drivers.unlisted.is_some() {
                // Nothing lists again while the dialog is open.
                Some(format!(
                    "{picked} couldn't be listed. Pick Session, or reopen Follow up…."
                ))
            } else {
                Some(format!(
                    "{picked} isn't listed yet. Try again, or pick Session."
                ))
            }
        });
        if let Some(why) = unsendable {
            self.say(why, cx);
            return;
        }
        let text = self
            .input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_string())
            .unwrap_or_default();
        cx.emit(SheetEvent::Chose(choice.clone(), text));
    }
}

impl Sheet {
    /// Session and the repo's workflows, with what is wrong with any of them.
    fn driver_row(&self, drivers: &Drivers, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
        let segment = |at: usize, selector: String, picked: bool| {
            let hover = theme.bg_hover;
            typeset(div(), pb_theme::LABEL)
                .id(("sheet-driver", at))
                .debug_selector(|| selector)
                .flex()
                .items_center()
                .gap(px(pb_theme::SPACE_2))
                .h(px(pb_theme::SIZE_CONTROL))
                .px(px(pb_theme::SPACE_3))
                .rounded(px(pb_theme::RADIUS_1))
                .border_1()
                .border_color(theme.line_strong)
                .text_color(if picked { theme.text_1 } else { theme.text_2 })
                .hover(|style| style.bg(hover))
                .when(picked, |segment| segment.bg(theme.bg_raised))
                // The keys stay in the line, so ⏎ still sends.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        };
        let session = segment(0, "sheet-driver-session".into(), drivers.picked.is_none())
            .child("Session")
            .on_click(cx.listener(|sheet, _, _, cx| sheet.pick(None, cx)));
        let workflows = drivers.workflows.iter().enumerate().map(|(at, one)| {
            let id = one.id.clone();
            let broken = one.error.is_some();
            segment(
                at + 1,
                format!("sheet-driver-{id}"),
                drivers.picked.as_ref() == Some(&one.id),
            )
            .when(broken, |segment| {
                segment
                    .text_color(theme.text_3)
                    .child(Led::new(Tone::Failed).theme(theme.clone()))
            })
            .child(one.name.clone().unwrap_or_else(|| one.id.clone()))
            .on_click(cx.listener(move |sheet, _, _, cx| sheet.pick(Some(id.clone()), cx)))
            .into_any_element()
        });
        let workflows: Vec<AnyElement> = workflows.collect();
        let errors = drivers.workflows.iter().filter_map(|one| {
            let error = one.error.as_ref()?;
            Some(format!("{} can't be used: {error}", one.id))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(pb_theme::SPACE_1))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(pb_theme::SPACE_1))
                    .child(session)
                    .children(workflows),
            )
            .children(errors.chain(drivers.unlisted.clone()).map(|why| {
                typeset(div(), pb_theme::SMALL)
                    .text_color(theme.failed)
                    .child(why)
            }))
    }
}

impl Render for Sheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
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
        let drivers = self
            .drivers
            .as_ref()
            .map(|drivers| self.driver_row(drivers, &theme, cx));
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
            .children(drivers)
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
