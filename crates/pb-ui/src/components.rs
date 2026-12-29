//! The components the first screen needs, styled only through `pb-theme` tokens.

use gpui::{
    App, ElementId, InteractiveElement, IntoElement, ParentElement, RenderOnce, SharedString,
    Styled, Window, div, prelude::FluentBuilder as _, px,
};
use pb_theme::{SIZE_LED, SPACE_2, SPACE_3, Theme};

use crate::skin::{tokens, typeset};

/// The colour a state shows in; amber is "needs you now" and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Tone {
    NeedsYou,
    Running,
    Quiet,
    Failed,
}

fn tone_color(theme: &Theme, tone: Tone) -> gpui::Hsla {
    match tone {
        Tone::NeedsYou => theme.needs_you,
        Tone::Running => theme.ok,
        Tone::Quiet => theme.text_3,
        Tone::Failed => theme.failed,
    }
}

pub(crate) fn identity_color(theme: &Theme, mark: u8) -> gpui::Hsla {
    match mark {
        1 => theme.id_1,
        2 => theme.id_2,
        3 => theme.id_3,
        4 => theme.id_4,
        5 => theme.id_5,
        6 => theme.id_6,
        _ => theme.id_7,
    }
}

/// A status light.
#[derive(IntoElement)]
pub struct Led {
    tone: Tone,
    theme: Option<Theme>,
}

impl Led {
    pub fn new(tone: Tone) -> Self {
        Self { tone, theme: None }
    }

    /// Paints with `theme` instead of the one showing; the gallery shows both.
    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

impl RenderOnce for Led {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.unwrap_or_else(|| tokens(cx));
        div()
            .size(px(SIZE_LED))
            .flex_none()
            .rounded_full()
            .bg(tone_color(&theme, self.tone))
    }
}

/// A key: one filled per region, the rest outlined.
#[derive(IntoElement)]
pub struct Key {
    label: SharedString,
    hint: Option<SharedString>,
    filled: bool,
    disabled: bool,
    theme: Option<Theme>,
}

impl Key {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            hint: None,
            filled: false,
            disabled: false,
            theme: None,
        }
    }

    /// A key that does nothing yet: grey, no hover.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn filled(mut self, filled: bool) -> Self {
        self.filled = filled;
        self
    }

    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

impl RenderOnce for Key {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.unwrap_or_else(|| tokens(cx));
        let disabled = self.disabled;
        let (fg, bg) = if disabled {
            (theme.text_3, gpui::transparent_black())
        } else if self.filled {
            (theme.key_fill_fg, theme.key_fill_bg)
        } else {
            (theme.text_1, gpui::transparent_black())
        };
        let hover = theme.bg_raised;
        let filled = self.filled && !disabled;
        typeset(div(), pb_theme::LABEL)
            .id(ElementId::Name(self.label.clone()))
            .h(px(pb_theme::SIZE_CONTROL))
            .px(px(SPACE_3))
            .flex()
            .items_center()
            .gap(px(SPACE_2))
            .rounded(px(pb_theme::RADIUS_1))
            .text_color(fg)
            .bg(bg)
            .when(!filled, |key| {
                key.border_1()
                    .border_color(theme.line_strong)
                    .hover(|key| key.bg(hover))
            })
            .child(self.label)
            .when_some(self.hint, |key, hint| {
                key.child(typeset(div(), pb_theme::MONO_XS).text_color(fg).child(hint))
            })
    }
}
