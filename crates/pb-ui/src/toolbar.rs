//! The window's toolbar (D55): the open patch and Asks, in the row of the
//! traffic lights.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ClickEvent, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, RenderOnce,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, px, svg,
};
use pb_theme::{SPACE_1, SPACE_2, SPACE_3, Theme};

use crate::skin::{tokens, typeset};
use crate::store::Link;
use crate::tree::repo_name;

type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// How much sooner the title shrinks than the link's state.
const TITLE_SHRINK: f32 = 1000.0;

/// The patch the toolbar names.
struct Named {
    repo: SharedString,
    title: SharedString,
    branch: SharedString,
}

/// The strip in the row of the traffic lights: the open patch, or the app's
/// name; the link's state while it is down; and Asks.
#[derive(IntoElement)]
pub struct Toolbar {
    patch: Option<Named>,
    copied: bool,
    asks: Option<usize>,
    link: Link,
    theme: Option<Theme>,
    on_copy: Option<Click>,
    on_asks: Option<Click>,
    on_new_patch: Option<Click>,
}

impl Toolbar {
    pub fn new(link: Link) -> Self {
        Self {
            patch: None,
            copied: false,
            asks: None,
            link,
            theme: None,
            on_copy: None,
            on_asks: None,
            on_new_patch: None,
        }
    }

    /// Names the open patch: `repo` is its repo's path, `branch` may be empty.
    pub fn patch(mut self, repo: &str, title: &str, branch: &str) -> Self {
        self.patch = Some(Named {
            repo: repo_name(repo).to_string().into(),
            title: title.to_string().into(),
            branch: branch.to_string().into(),
        });
        self
    }

    /// Says the branch was just copied.
    pub fn copied(mut self, copied: bool) -> Self {
        self.copied = copied;
        self
    }

    /// Shows the Asks button with `open` asks.
    pub fn asks(mut self, open: usize) -> Self {
        self.asks = Some(open);
        self
    }

    pub fn on_copy(mut self, click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_copy = Some(Box::new(click));
        self
    }

    pub fn on_asks(mut self, click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_asks = Some(Box::new(click));
        self
    }

    pub fn on_new_patch(
        mut self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_new_patch = Some(Box::new(click));
        self
    }

    pub fn theme(mut self, theme: Theme) -> Self {
        self.theme = Some(theme);
        self
    }
}

/// What the toolbar says about the link; nothing while connected.
fn link_text(link: &Link) -> Option<String> {
    match link {
        Link::Connecting { why: None } => Some("connecting…".to_string()),
        Link::Connecting { why: Some(why) } => Some(format!("can't reach the daemon: {why}")),
        Link::Reconnecting { why } => Some(format!("reconnecting… {why}")),
        Link::Connected => None,
    }
}

/// Something in the toolbar that takes a click and leaves the keys where
/// they are, so a terminal goes on getting them.
fn clickable(id: &'static str, theme: &Theme, click: Option<Click>) -> Stateful<Div> {
    let hover = theme.bg_raised;
    div()
        .id(id)
        .debug_selector(|| id.to_string())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(SPACE_2))
        .h(px(pb_theme::SIZE_CONTROL))
        .px(px(SPACE_2))
        .rounded(px(pb_theme::RADIUS_1))
        .hover(|style| style.bg(hover))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .when_some(click, |element, click| element.on_click(click))
}

fn branch(theme: &Theme, name: SharedString, click: Option<Click>) -> Stateful<Div> {
    let selector = format!("toolbar-branch-{name}");
    clickable("toolbar-branch", theme, click)
        .child(
            svg()
                .path("icons/branch.svg")
                .size(px(pb_theme::SMALL.size))
                .text_color(theme.text_2),
        )
        .child(
            typeset(div(), pb_theme::MONO)
                .debug_selector(|| selector)
                .text_color(theme.text_2)
                .child(name),
        )
}

/// `Asks`, amber with their count while any is open.
fn asks_button(theme: &Theme, open: usize, click: Option<Click>) -> Stateful<Div> {
    let border = if open > 0 {
        theme.needs_you
    } else {
        theme.line_strong
    };
    clickable("toolbar-asks", theme, click)
        .border_1()
        .border_color(border)
        .child(
            typeset(div(), pb_theme::LABEL)
                .text_color(theme.text_1)
                .child("Asks"),
        )
        .when(open > 0, |button| {
            button.child(
                typeset(div(), pb_theme::MONO)
                    .debug_selector(|| format!("toolbar-asks-count-{open}"))
                    .px(px(SPACE_1))
                    .rounded(px(pb_theme::RADIUS_1))
                    .bg(theme.needs_you)
                    .text_color(theme.bg_panel)
                    .child(open.to_string()),
            )
        })
        .child(
            typeset(div(), pb_theme::MONO)
                .text_color(theme.text_3)
                .child("⌘K"),
        )
}

fn new_patch_button(theme: &Theme, click: Option<Click>) -> Stateful<Div> {
    clickable("new-patch-key", theme, click)
        .border_1()
        .border_color(theme.line_strong)
        .child(
            svg()
                .path("icons/plus.svg")
                .size(px(pb_theme::SMALL.size))
                .text_color(theme.text_1),
        )
        .child(
            typeset(div(), pb_theme::LABEL)
                .text_color(theme.text_1)
                .child("New patch"),
        )
        .child(
            typeset(div(), pb_theme::MONO)
                .text_color(theme.text_3)
                .child("⌘N"),
        )
}

impl RenderOnce for Toolbar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme.unwrap_or_else(|| tokens(cx));
        let link_color = match self.link {
            Link::Connecting { why: None } => theme.text_3,
            _ => theme.failed,
        };
        let link = link_text(&self.link);
        // Room for the traffic lights over the transparent title bar; macOS
        // hides them in fullscreen.
        let left = if window.is_fullscreen() {
            SPACE_3
        } else {
            pb_theme::SIZE_TRAFFIC_LIGHTS
        };
        let bar = typeset(div(), pb_theme::BODY_STRONG)
            .size_full()
            .flex()
            .items_center()
            .gap(px(SPACE_2))
            .pl(px(left))
            .pr(px(SPACE_3))
            .bg(theme.bg_panel)
            .border_b_1()
            .border_color(theme.line)
            .text_color(theme.text_1)
            .child(new_patch_button(&theme, self.on_new_patch));
        let bar = match self.patch {
            None => bar.child(
                div()
                    .debug_selector(|| "toolbar-app-name".to_string())
                    .child("Patchbay"),
            ),
            Some(patch) => {
                let repo = format!("toolbar-repo-{}", patch.repo);
                let title = format!("toolbar-title-{}", patch.title);
                bar.child(
                    typeset(div(), pb_theme::SMALL)
                        .debug_selector(|| repo)
                        .flex_none()
                        .text_color(theme.text_3)
                        .child(format!("{} /", patch.repo)),
                )
                .child(
                    div()
                        .debug_selector(|| title)
                        .min_w_0()
                        // Gives way before the link's state does.
                        .flex_shrink(TITLE_SHRINK)
                        .truncate()
                        .child(patch.title),
                )
                .when(!patch.branch.is_empty(), |bar| {
                    bar.child(branch(&theme, patch.branch, self.on_copy))
                })
                .when(self.copied, |bar| {
                    bar.child(
                        typeset(div(), pb_theme::SMALL)
                            .debug_selector(|| "toolbar-copied".to_string())
                            .flex_none()
                            .text_color(theme.text_2)
                            .child("Copied"),
                    )
                })
            }
        };
        bar.child(div().flex_1())
            .when_some(link, |bar, text| {
                bar.child(
                    typeset(div(), pb_theme::SMALL)
                        .debug_selector(|| "toolbar-link".to_string())
                        .min_w_0()
                        // Two lines fit the bar, and a refusal ends with the
                        // command to run.
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_color(link_color)
                        .child(text),
                )
            })
            .when_some(self.asks, |bar, open| {
                bar.child(asks_button(&theme, open, self.on_asks))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, px};
    use pb_proto::PatchSummary;

    use super::link_text;
    use crate::shell::Shell;
    use crate::store::Heard;
    use crate::store::Link;
    use crate::store::tests::{ask, patch};

    type Cx<'a> = &'a mut VisualTestContext;

    fn open<'a>(
        cx: &'a mut TestAppContext,
        patches: Vec<PatchSummary>,
    ) -> (Entity<Shell>, mpsc::Sender<Heard>, Cx<'a>) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::skin::set(cx, pb_theme::Appearance::Dark);
            crate::shell::bind_keys(cx);
        });
        let (tell, heard) = mpsc::channel();
        let _ = tell.send(Heard::Patches(patches));
        let (shell, cx) = cx.add_window_view(|window, cx| Shell::open_in(window, cx, heard, None));
        cx.update(|window, cx| {
            let focus = shell.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        (shell, tell, cx)
    }

    fn say(tell: &mpsc::Sender<Heard>, item: Heard, cx: Cx<'_>) {
        let _ = tell.send(item);
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
    }

    fn pick(shell: &Entity<Shell>, cx: Cx<'_>, n: u8) {
        let id = patch(n, "running").id;
        cx.update(|_, cx| shell.update(cx, |shell, cx| shell.pick(id, cx)));
        cx.run_until_parked();
    }

    fn bounds(cx: Cx<'_>, id: &'static str) -> Option<Bounds<Pixels>> {
        cx.run_until_parked();
        cx.debug_bounds(id)
    }

    fn click(cx: Cx<'_>, id: &'static str) {
        let at = bounds(cx, id).unwrap_or_else(|| panic!("{id} is drawn"));
        cx.simulate_click(at.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn patches() -> Vec<PatchSummary> {
        vec![patch(1, "running"), patch(2, "running")]
    }

    #[test]
    fn before_the_first_connect_the_toolbar_says_why() {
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

    #[gpui::test]
    fn the_toolbar_leaves_no_room_for_hidden_window_buttons(cx: &mut TestAppContext) {
        let (_shell, _tell, cx) = open(cx, patches());
        let left = |cx: Cx<'_>| bounds(cx, "new-patch-key").expect("New patch").left();
        let toggle = |cx: Cx<'_>| {
            cx.update(|window, _| {
                window.toggle_fullscreen();
                window.refresh();
            });
        };
        let windowed = left(cx);
        assert!(
            windowed >= px(pb_theme::SIZE_TRAFFIC_LIGHTS),
            "{windowed:?}"
        );

        toggle(cx);

        let fullscreen = left(cx);
        assert!(fullscreen <= px(pb_theme::SPACE_3), "{fullscreen:?}");

        toggle(cx);

        assert_eq!(left(cx), windowed, "the buttons are back");
    }

    #[gpui::test]
    fn the_toolbar_shows_the_open_patchs_repo_title_and_branch(cx: &mut TestAppContext) {
        let mut dir = patch(3, "running");
        dir.branch = String::new();
        let mut all = patches();
        all.push(dir);
        let (shell, _tell, cx) = open(cx, all);

        pick(&shell, cx, 1);

        assert!(bounds(cx, "toolbar-repo-patchbay").is_some());
        assert!(bounds(cx, "toolbar-title-patch-1").is_some());
        assert!(bounds(cx, "toolbar-branch-pb/1").is_some());
        assert_eq!(bounds(cx, "toolbar-app-name"), None);

        pick(&shell, cx, 2);

        assert!(bounds(cx, "toolbar-title-patch-2").is_some());
        assert!(bounds(cx, "toolbar-branch-pb/2").is_some());
        assert_eq!(bounds(cx, "toolbar-title-patch-1"), None);

        pick(&shell, cx, 3);

        assert!(bounds(cx, "toolbar-title-patch-3").is_some());
        assert_eq!(bounds(cx, "toolbar-branch"), None, "no branch, none shown");
    }

    #[gpui::test]
    fn with_no_patch_open_the_toolbar_shows_the_app_name(cx: &mut TestAppContext) {
        let (_shell, _tell, cx) = open(cx, patches());

        assert!(bounds(cx, "toolbar-app-name").is_some());
        assert_eq!(bounds(cx, "toolbar-title-patch-1"), None);
        assert_eq!(bounds(cx, "toolbar-branch"), None);
    }

    #[gpui::test]
    fn clicking_the_branch_copies_it(cx: &mut TestAppContext) {
        let (shell, _tell, cx) = open(cx, patches());
        pick(&shell, cx, 1);

        click(cx, "toolbar-branch");

        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("pb/1"));
        assert!(bounds(cx, "toolbar-copied").is_some());

        cx.executor().advance_clock(Duration::from_secs(3));

        assert_eq!(bounds(cx, "toolbar-copied"), None, "the note is short");
    }

    #[gpui::test]
    fn the_toolbar_asks_button_counts_open_asks_and_opens_the_queue(cx: &mut TestAppContext) {
        let (shell, tell, cx) = open(cx, patches());
        cx.dispatch_action(crate::menus::ToggleRail);
        assert!(bounds(cx, "toolbar-asks").is_some());
        assert_eq!(bounds(cx, "toolbar-asks-count-0"), None, "no count of none");

        say(
            &tell,
            Heard::Asks(vec![ask(1, 1, "permission"), ask(2, 2, "permission")]),
            cx,
        );

        assert!(bounds(cx, "toolbar-asks-count-2").is_some());

        click(cx, "toolbar-asks");

        assert!(cx.update(|_, cx| shell.read(cx).layer.is_some()));
    }

    #[gpui::test]
    fn the_toolbar_asks_button_is_hidden_while_the_asks_widget_shows(cx: &mut TestAppContext) {
        let (_shell, _tell, cx) = open(cx, patches());
        assert!(bounds(cx, "widget-rail").is_some());
        assert_eq!(bounds(cx, "toolbar-asks"), None);

        cx.dispatch_action(crate::menus::ToggleRail);

        assert!(bounds(cx, "toolbar-asks").is_some());

        cx.dispatch_action(crate::menus::ToggleRail);

        assert_eq!(bounds(cx, "toolbar-asks"), None);
    }

    #[gpui::test]
    fn a_long_title_leaves_the_branch_and_asks_whole(cx: &mut TestAppContext) {
        let mut long = patch(1, "running");
        long.name = "long ".repeat(100);
        let (shell, _tell, cx) = open(cx, vec![long]);
        cx.dispatch_action(crate::menus::ToggleRail);

        pick(&shell, cx, 1);

        let branch = bounds(cx, "toolbar-branch").expect("the branch");
        let bar = bounds(cx, "toolbar").expect("the toolbar");
        let asks = bounds(cx, "toolbar-asks").expect("asks");

        assert!(branch.right() <= asks.left(), "{branch:?} {asks:?}");
        assert!(asks.right() <= bar.right(), "{asks:?} {bar:?}");
    }

    /// The refusal ends with the command to run, so its end must show.
    #[gpui::test]
    fn a_refused_reconnect_shows_whole_beside_a_long_title(cx: &mut TestAppContext) {
        let mut long = patch(1, "running");
        long.name = "long ".repeat(100);
        let (shell, tell, cx) = open(cx, vec![long]);
        cx.dispatch_action(crate::menus::ToggleRail);
        cx.simulate_resize(crate::window::MIN_SIZE);
        pick(&shell, cx, 1);
        let why = "the daemon speaks protocol 0.13.0, this client 0.14.0; \
                   restart it with `patchbay daemon restart`";

        say(&tell, Heard::Lost(why.into()), cx);

        let link = bounds(cx, "toolbar-link").expect("the link's state");
        let bar = bounds(cx, "toolbar").expect("the toolbar");
        let branch = bounds(cx, "toolbar-branch").expect("the branch");
        let asks = bounds(cx, "toolbar-asks").expect("asks");
        let text = format!("reconnecting… {why}");
        // The test platform draws every character 0.6 em wide. A line may end
        // up to a word early.
        let advance = pb_theme::SMALL.size * 0.6;
        let longest = text.split(' ').map(str::len).max().unwrap_or(0);
        let needed = px(advance * (text.chars().count() + longest) as f32 / 2.0);

        assert_eq!(link.size.height, px(2.0 * pb_theme::SMALL.line_height));
        assert!(link.size.width >= needed, "{link:?} needs {needed:?}");
        assert!(link.top() >= bar.top() && link.bottom() <= bar.bottom());
        assert!(branch.right() <= link.left(), "{branch:?} {link:?}");
        assert!(link.right() <= asks.left(), "{link:?} {asks:?}");
        assert!(asks.right() <= bar.right(), "{asks:?} {bar:?}");
    }
}
