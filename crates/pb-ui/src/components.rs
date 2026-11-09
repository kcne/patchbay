//! The components the first screen needs, styled only through `pb-theme` tokens.

use gpui::{
    App, ClickEvent, ElementId, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use pb_proto::PatchSummary;
use pb_theme::{SIZE_GROUP_HEAD, SIZE_LED, SIZE_ROW, SPACE_2, SPACE_3, Theme};

use crate::skin::{tokens, typeset};
use crate::store::{Counts, GroupKind, Link, identity_mark};

/// The colour a state shows in; amber is "needs you now" and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Tone {
    NeedsYou,
    Running,
    Quiet,
    Failed,
}

impl From<GroupKind> for Tone {
    fn from(kind: GroupKind) -> Self {
        match kind {
            GroupKind::NeedsYou => Tone::NeedsYou,
            GroupKind::Stuck => Tone::Failed,
            GroupKind::Running | GroupKind::Finished => Tone::Running,
            GroupKind::Waiting | GroupKind::Paused => Tone::Quiet,
        }
    }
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

/// A group's head in the patch list.
#[derive(IntoElement)]
pub struct GroupHead {
    kind: GroupKind,
    count: usize,
    theme: Option<Theme>,
}

impl GroupHead {
    pub fn new(kind: GroupKind, count: usize) -> Self {
        Self {
            kind,
            count,
            theme: None,
        }
    }

    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

pub fn group_name(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::NeedsYou => "Needs you",
        GroupKind::Stuck => "Stuck",
        GroupKind::Running => "Running",
        GroupKind::Waiting => "Waiting",
        GroupKind::Paused => "Paused",
        GroupKind::Finished => "Finished",
    }
}

impl RenderOnce for GroupHead {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.unwrap_or_else(|| tokens(cx));
        let color = match self.kind {
            GroupKind::NeedsYou => theme.needs_you,
            GroupKind::Stuck => theme.failed,
            _ => theme.text_3,
        };
        typeset(div(), pb_theme::EYEBROW)
            .h(px(SIZE_GROUP_HEAD))
            .px(px(SPACE_3))
            .flex()
            .items_center()
            .justify_between()
            .text_color(color)
            .child(group_name(self.kind).to_uppercase())
            .child(typeset(div(), pb_theme::MONO_XS).child(self.count.to_string()))
    }
}

type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// One patch in the list. Keeps room on the right for a time (#286).
#[derive(IntoElement)]
pub struct PatchRow {
    summary: PatchSummary,
    kind: GroupKind,
    picked: bool,
    on_click: Option<OnClick>,
    theme: Option<Theme>,
}

impl PatchRow {
    pub fn new(summary: &PatchSummary, kind: GroupKind) -> Self {
        Self {
            summary: summary.clone(),
            kind,
            picked: false,
            on_click: None,
            theme: None,
        }
    }

    pub fn picked(mut self, picked: bool) -> Self {
        self.picked = picked;
        self
    }

    /// Runs when the row is clicked; the list picks the row with it.
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

impl RenderOnce for PatchRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.unwrap_or_else(|| tokens(cx));
        let mark = identity_color(&theme, identity_mark(&self.summary.id));
        let washed = match self.kind {
            GroupKind::NeedsYou => theme.needs_you_wash,
            GroupKind::Stuck => theme.failed_wash,
            _ => gpui::transparent_black(),
        };
        let background = if self.picked {
            theme.bg_selected
        } else {
            washed
        };
        let name_color = name_color(&theme, self.kind, self.picked);
        let hover = theme.bg_hover;
        let step = self
            .summary
            .step
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        let selector = format!("patch-row-{}", self.summary.name);
        div()
            .id(ElementId::Name(self.summary.id.to_string().into()))
            .debug_selector(|| selector)
            .when_some(self.on_click, |row, handler| row.on_click(handler))
            .h(px(SIZE_ROW))
            .px(px(SPACE_3))
            .flex()
            .items_center()
            .gap(px(SPACE_2))
            .rounded(px(pb_theme::RADIUS_1))
            .bg(background)
            .hover(|row| row.bg(hover))
            .child(
                div()
                    .size(px(pb_theme::SIZE_ID_MARK))
                    .flex_none()
                    .rounded(px(pb_theme::RADIUS_MARK))
                    .bg(mark),
            )
            .child(Led::new(Tone::from(self.kind)).theme(theme.clone()))
            .child(
                typeset(div(), pb_theme::BODY)
                    .flex_1()
                    .truncate()
                    .text_color(name_color)
                    .child(self.summary.name),
            )
            .child(
                typeset(div(), pb_theme::MONO_XS)
                    .text_color(theme.text_3)
                    .child(step),
            )
    }
}

/// A title-bar count's mark and word, as the issue spells them.
fn count_label(tone: Tone) -> (&'static str, &'static str) {
    match tone {
        Tone::NeedsYou => ("◆", "needs you"),
        _ => ("●", "running"),
    }
}

/// What the title bar says about the link; nothing while connected.
fn link_text(link: &Link) -> Option<String> {
    match link {
        Link::Connecting { why: None } => Some("connecting…".to_string()),
        Link::Connecting { why: Some(why) } => Some(format!("can't reach the daemon: {why}")),
        Link::Reconnecting { why } => Some(format!("reconnecting… {why}")),
        Link::Connected => None,
    }
}

/// A washed or picked row names its patch in `text-1`, the rest in `text-2`.
fn name_color(theme: &Theme, kind: GroupKind, picked: bool) -> gpui::Hsla {
    let washed = matches!(kind, GroupKind::NeedsYou | GroupKind::Stuck);
    if picked || washed {
        theme.text_1
    } else {
        theme.text_2
    }
}

/// The title bar: repo, the two counts, and the link's state.
#[derive(IntoElement)]
pub struct TitleBar {
    counts: Counts,
    repo: Option<String>,
    link: Link,
    theme: Option<Theme>,
}

impl TitleBar {
    pub fn new(counts: Counts, repo: Option<String>, link: Link) -> Self {
        Self {
            counts,
            repo,
            link,
            theme: None,
        }
    }

    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

impl RenderOnce for TitleBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.unwrap_or_else(|| tokens(cx));
        let count = |tone, n: usize| {
            let (mark, word) = count_label(tone);
            div()
                .flex()
                .items_center()
                .gap(px(pb_theme::SPACE_1))
                .child(
                    typeset(div(), pb_theme::SMALL)
                        .text_color(tone_color(&theme, tone))
                        .child(mark),
                )
                .child(
                    typeset(div(), pb_theme::MONO)
                        .text_color(theme.text_1)
                        .child(n.to_string()),
                )
                .child(
                    typeset(div(), pb_theme::SMALL)
                        .text_color(theme.text_2)
                        .child(word.to_string()),
                )
        };
        let link_color = match self.link {
            Link::Connecting { why: None } => theme.text_3,
            _ => theme.failed,
        };
        let link = link_text(&self.link).map(|text| (text, link_color));
        typeset(div(), pb_theme::BODY_STRONG)
            .size_full()
            .flex()
            .items_center()
            .gap(px(pb_theme::SPACE_4))
            // Room for the traffic lights over the transparent title bar.
            .pl(px(pb_theme::SIZE_TRAFFIC_LIGHTS))
            .pr(px(SPACE_3))
            .text_color(theme.text_1)
            .child(self.repo.unwrap_or_default())
            .child(count(Tone::NeedsYou, self.counts.needs_you))
            .child(count(Tone::Running, self.counts.running))
            .when_some(link, |bar, (text, color)| {
                bar.child(
                    typeset(div(), pb_theme::SMALL)
                        .ml_auto()
                        .text_color(color)
                        .child(text),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_bar_reads_needs_you_with_its_mark() {
        assert_eq!(count_label(Tone::NeedsYou), ("◆", "needs you"));
        assert_eq!(count_label(Tone::Running), ("●", "running"));
    }

    #[test]
    fn before_the_first_connect_the_title_bar_says_why() {
        assert_eq!(link_text(&Link::Connected), None);
        assert_eq!(
            link_text(&Link::Connecting { why: None }).as_deref(),
            Some("connecting…")
        );
        assert_eq!(
            link_text(&Link::Connecting {
                why: Some("no daemon socket".into())
            })
            .as_deref(),
            Some("can't reach the daemon: no daemon socket")
        );
        assert_eq!(
            link_text(&Link::Reconnecting {
                why: "hung up".into()
            })
            .as_deref(),
            Some("reconnecting… hung up")
        );
    }

    #[test]
    fn a_washed_or_picked_row_names_its_patch_in_text_1() {
        let theme = Theme::dark();

        assert_eq!(name_color(&theme, GroupKind::NeedsYou, false), theme.text_1);
        assert_eq!(name_color(&theme, GroupKind::Stuck, false), theme.text_1);
        assert_eq!(name_color(&theme, GroupKind::Running, true), theme.text_1);
        assert_eq!(name_color(&theme, GroupKind::Running, false), theme.text_2);
    }
}
