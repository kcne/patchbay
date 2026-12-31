//! The new-patch composer: repo, brief, driver and autonomy, in the middle pane
//! (D55). It holds the draft, which lasts until the patch starts or the app quits.

use gpui::{
    AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    PathPromptOptions, Render, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    anchored, deferred, div, point, prelude::FluentBuilder as _, px, svg,
};
use gpui_component::input::{
    Enter, Escape, Input, InputEvent, InputState, Textarea, TextareaState,
};
use pb_proto::{Autonomy, Method, PatchStart, WorkflowEntry};
use pb_theme::{SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_6, TextStyle, Theme};

use crate::components::{Key, Led, Tone};
use crate::skin::{tokens, typeset};
use crate::store::{Link, Store};
use crate::tree::repo_name;

/// How many lines the brief starts with, and grows to before it scrolls.
const BRIEF_ROWS: (usize, usize) = (6, 16);

pub(crate) enum ComposerEvent {
    /// A call for the daemon: `workflow.list` or `patch.start`.
    Send(Method),
    /// Esc: back to what was shown before.
    Leave,
}

/// A list floating over the composer, opened from one of its chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Menu {
    Repo,
    Driver,
    Autonomy,
}

pub(crate) struct Composer {
    store: Entity<Store>,
    brief: Entity<TextareaState>,
    name: Entity<InputState>,
    branch: Entity<InputState>,
    repo: Option<String>,
    /// Folders picked in the macOS picker, newest first.
    chosen: Vec<String>,
    /// The open list, at most one.
    menu: Option<Menu>,
    more: bool,
    /// The picked workflow's id; none is a session. It stays picked when the
    /// workflow breaks or goes away, and then nothing starts.
    driver: Option<String>,
    autonomy: Option<Autonomy>,
    /// The repo's workflows, as last listed.
    workflows: Vec<WorkflowEntry>,
    /// Why they couldn't be listed.
    unlisted: Option<String>,
    /// A `patch.start` is on its way.
    starting: bool,
    /// Why the daemon refused the last one.
    why: Option<String>,
    /// Paints with this instead of the one showing; the gallery shows both.
    pub(crate) theme: Option<Theme>,
    focus: FocusHandle,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.brief.read(cx).focus_handle(cx)
    }
}

impl Composer {
    /// A fresh draft in `last`, the repo the last patch was started in, else
    /// in the newest one.
    pub(crate) fn new(
        store: Entity<Store>,
        last: Option<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let brief = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(BRIEF_ROWS.0, BRIEF_ROWS.1)
                .placeholder("What should be done?")
        });
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("from the brief"));
        let branch = cx.new(|cx| InputState::new(window, cx).placeholder("pb/<name>"));
        cx.subscribe(&brief, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        // The patches may not be heard yet when the composer opens.
        cx.observe(&store, |composer, _, cx| {
            if composer.repo.is_none()
                && let Some(repo) = composer.repos(cx).into_iter().next()
            {
                composer.pick_repo(repo, cx);
            }
            cx.notify();
        })
        .detach();
        let repo = last.or_else(|| store.read(cx).repos().into_iter().next());
        Self {
            store,
            brief,
            name,
            branch,
            repo,
            chosen: Vec::new(),
            menu: None,
            more: false,
            driver: None,
            autonomy: None,
            workflows: Vec::new(),
            unlisted: None,
            starting: false,
            why: None,
            theme: None,
            focus: cx.focus_handle(),
        }
    }

    /// Whether the keys are anywhere in the composer.
    pub(crate) fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    pub(crate) fn repo(&self) -> Option<&str> {
        self.repo.as_deref()
    }

    /// Asks for the repo's workflows again: their files may have changed.
    pub(crate) fn reload(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(repo) = self.repo.clone() {
            cx.emit(ComposerEvent::Send(Method::WorkflowList { repo }));
        }
    }

    /// The daemon's reply to a `workflow.list`; one for a repo no longer
    /// picked is dropped.
    pub(crate) fn listed(
        &mut self,
        repo: &str,
        result: Result<Vec<WorkflowEntry>, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.repo() != Some(repo) {
            return;
        }
        match result {
            Ok(workflows) => {
                self.workflows = workflows;
                self.unlisted = None;
            }
            // What was listed before still stands.
            Err(why) => self.unlisted = Some(why),
        }
        cx.notify();
    }

    /// The daemon refused the start: the draft stays, and says why.
    pub(crate) fn refused(&mut self, why: String, cx: &mut Context<'_, Self>) {
        self.starting = false;
        self.why = Some(why);
        cx.notify();
    }

    pub(crate) fn set_brief(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let text = text.to_string();
        self.brief
            .update(cx, |brief, cx| brief.set_value(text, window, cx));
        cx.notify();
    }

    /// Picks the workflow `id`, unless it can't be used; none is a session.
    pub(crate) fn pick_driver(&mut self, id: Option<String>, cx: &mut Context<'_, Self>) {
        if self.starting {
            return;
        }
        let usable = id.as_ref().is_none_or(|id| {
            self.workflows
                .iter()
                .any(|one| one.id == *id && one.error.is_none())
        });
        if usable {
            self.driver = id;
            self.menu = None;
            cx.notify();
        }
    }

    fn picked_workflow(&self) -> Option<&WorkflowEntry> {
        let id = self.driver.as_ref()?;
        self.workflows
            .iter()
            .find(|one| one.id == *id && one.error.is_none())
    }

    /// The picked workflow's id, when it can't be used any more.
    fn lost_driver(&self) -> Option<&str> {
        self.driver
            .as_deref()
            .filter(|_| self.picked_workflow().is_none())
    }

    /// Opens `menu`, or closes it when it is the open one.
    pub(crate) fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<'_, Self>) {
        if self.starting {
            return;
        }
        self.menu = (self.menu != Some(menu)).then_some(menu);
        cx.notify();
    }

    pub(crate) fn close_menu(&mut self, cx: &mut Context<'_, Self>) {
        self.menu = None;
        cx.notify();
    }

    /// Esc: closes the open list, else leaves.
    fn escape(&mut self, cx: &mut Context<'_, Self>) {
        match self.menu {
            Some(_) => self.close_menu(cx),
            None => cx.emit(ComposerEvent::Leave),
        }
    }

    pub(crate) fn toggle_more(&mut self, cx: &mut Context<'_, Self>) {
        self.more = !self.more;
        cx.notify();
    }

    fn pick_repo(&mut self, repo: String, cx: &mut Context<'_, Self>) {
        if self.starting {
            return;
        }
        self.menu = None;
        if self.repo() != Some(repo.as_str()) {
            self.repo = Some(repo);
            self.driver = None;
            self.workflows.clear();
            self.unlisted = None;
            self.reload(cx);
        }
        cx.notify();
    }

    /// The chosen folders, then the known patches' repos, each once.
    fn repos(&self, cx: &App) -> Vec<String> {
        let mut repos = self.chosen.clone();
        for repo in self.store.read(cx).repos() {
            if !repos.contains(&repo) {
                repos.push(repo);
            }
        }
        repos
    }

    fn choose_folder(&mut self, cx: &mut Context<'_, Self>) {
        if self.starting {
            return;
        }
        self.menu = None;
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |composer, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = composer.update(cx, |composer, cx| match path.to_str() {
                Some(path) => {
                    let path = path.to_string();
                    composer.chosen.retain(|held| *held != path);
                    composer.chosen.insert(0, path.clone());
                    composer.pick_repo(path, cx);
                }
                None => {
                    composer.why = Some("That folder's path isn't text.".to_string());
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn brief_text(&self, cx: &App) -> String {
        self.brief.read(cx).value().trim().to_string()
    }

    fn connected(&self, cx: &App) -> bool {
        self.store.read(cx).link == Link::Connected
    }

    fn can_start(&self, cx: &App) -> bool {
        !self.starting
            && self.connected(cx)
            && self.repo.is_some()
            && self.lost_driver().is_none()
            && !self.brief_text(cx).is_empty()
    }

    /// Sends `patch.start`, unless one is on its way, the daemon is away, the
    /// picked workflow can't be used, or the draft lacks a repo or a brief.
    /// Until the daemon answers, the draft can't be changed.
    pub(crate) fn start(&mut self, cx: &mut Context<'_, Self>) {
        if !self.can_start(cx) {
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let filled = |input: &Entity<InputState>| {
            let text = input.read(cx).value().trim().to_string();
            (!text.is_empty()).then_some(text)
        };
        let call = PatchStart {
            repo,
            workflow: self.picked_workflow().map(|one| one.source.clone()),
            brief: self.brief_text(cx),
            name: filled(&self.name),
            branch: filled(&self.branch),
            reuse_branch: false,
            autonomy: self.autonomy,
        };
        self.starting = true;
        self.menu = None;
        self.why = None;
        cx.emit(ComposerEvent::Send(Method::PatchStart(call)));
        cx.notify();
    }
}

/// Something that takes a click and leaves the keys in the brief.
fn clickable(
    id: impl Into<ElementId>,
    selector: String,
    style: TextStyle,
    theme: &Theme,
) -> Stateful<Div> {
    let hover = theme.bg_hover;
    typeset(div(), style)
        .id(id)
        .debug_selector(|| selector)
        .flex()
        .items_center()
        .gap(px(SPACE_2))
        .h(px(pb_theme::SIZE_CONTROL))
        .px(px(SPACE_3))
        .rounded(px(pb_theme::RADIUS_1))
        .hover(|style| style.bg(hover))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

fn glyph(path: &'static str, color: gpui::Hsla) -> gpui::Svg {
    svg()
        .path(path)
        .size(px(pb_theme::SMALL.size))
        .flex_none()
        .text_color(color)
}

/// A chip along the bottom of the brief box.
fn chip(id: &'static str, open: bool, theme: &Theme) -> Stateful<Div> {
    clickable(id, id.into(), pb_theme::LABEL, theme)
        .min_w_0()
        .border_1()
        .border_color(if open {
            theme.accent
        } else {
            theme.line_strong
        })
}

/// Marks what a closed chip shows as picked. Out of the flow, so it widens
/// nothing.
fn mark(selector: String) -> Div {
    div().debug_selector(|| selector).absolute().size_0()
}

/// One entry of an open list: its name, and what there is to say of it.
fn option(
    id: impl Into<ElementId>,
    selector: String,
    picked: bool,
    theme: &Theme,
) -> Stateful<Div> {
    clickable(id, selector, pb_theme::BODY, theme)
        .flex_none()
        .h_auto()
        .py(px(SPACE_1))
        .items_start()
        .when(picked, |option| option.bg(theme.bg_selected))
        .child(
            div()
                .flex_none()
                .w(px(SPACE_4))
                .text_color(theme.accent)
                .child(if picked { "✓" } else { "" }),
        )
}

fn described(name: String, about: impl Into<SharedString>, color: gpui::Hsla) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .child(name)
        .child(
            typeset(div(), pb_theme::SMALL)
                .text_color(color)
                .child(about.into()),
        )
}

fn line(theme_color: gpui::Hsla, selector: String, text: impl Into<SharedString>) -> Div {
    typeset(div(), pb_theme::SMALL)
        .debug_selector(|| selector)
        .text_color(theme_color)
        .child(text.into())
}

impl Composer {
    /// `chip`, with `list` floating under it while open.
    fn with_menu(chip: Stateful<Div>, list: Option<Stateful<Div>>) -> Div {
        div()
            .relative()
            .min_w_0()
            .child(chip)
            .children(list.map(|list| {
                div()
                    .absolute()
                    .left_0()
                    .top(px(pb_theme::SIZE_CONTROL + SPACE_1))
                    .child(deferred(anchored().snap_to_window().child(list)).with_priority(2))
            }))
    }

    /// The box an open list is drawn in.
    fn menu_box(id: &'static str, theme: &Theme) -> Stateful<Div> {
        div()
            .id(id)
            .occlude()
            .w(px(pb_theme::SIZE_ASK_RAIL))
            .max_h(px(pb_theme::SIZE_GRAPH))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .py(px(SPACE_1))
            .rounded(px(pb_theme::RADIUS_2))
            .border_1()
            .border_color(theme.line_strong)
            .bg(theme.bg_panel)
            .text_color(theme.text_1)
    }

    /// Under an open list, over the rest of the window: a click there only
    /// closes the list.
    fn backdrop(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let size = window.viewport_size();
        deferred(anchored().position(point(px(0.0), px(0.0))).child(
            div().w(size.width).h(size.height).occlude().on_mouse_down(
                MouseButton::Left,
                cx.listener(|composer, _, window, cx| {
                    window.prevent_default();
                    composer.close_menu(cx);
                }),
            ),
        ))
        .with_priority(1)
        .into_any_element()
    }

    /// The repo chip, and its list while open.
    fn repo_chip(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
        let picked = match self.repo() {
            Some(repo) => {
                let selector = format!("composer-repo-picked-{repo}");
                div()
                    .debug_selector(|| selector)
                    .flex()
                    .gap(px(SPACE_2))
                    .min_w_0()
                    .child(repo_name(repo).to_string())
                    .child(
                        typeset(div(), pb_theme::MONO_XS)
                            .truncate()
                            .text_color(theme.text_3)
                            .child(repo.to_string()),
                    )
            }
            None => div()
                .text_color(theme.text_3)
                .child("Pick a repo or a folder"),
        };
        let open = self.menu == Some(Menu::Repo);
        let button = chip("composer-repo", open, theme)
            .child(glyph("icons/branch.svg", theme.text_2))
            .child(picked)
            .on_click(cx.listener(|composer, _, _, cx| composer.toggle_menu(Menu::Repo, cx)));
        let list = open.then(|| {
            let options = self.repos(cx).into_iter().enumerate().map(|(at, repo)| {
                let selector = format!("composer-repo-option-{at}-{repo}");
                let picked = self.repo() == Some(repo.as_str());
                option(("composer-repo-option", at), selector, picked, theme)
                    .child(described(
                        repo_name(&repo).to_string(),
                        repo.clone(),
                        theme.text_3,
                    ))
                    .on_click(
                        cx.listener(move |composer, _, _, cx| composer.pick_repo(repo.clone(), cx)),
                    )
                    .into_any_element()
            });
            let options: Vec<AnyElement> = options.collect();
            Self::menu_box("composer-repos", theme)
                .children(options)
                .child(
                    option(
                        "composer-choose-folder",
                        "composer-choose-folder".into(),
                        false,
                        theme,
                    )
                    .text_color(theme.text_2)
                    .child("Choose folder…")
                    .on_click(cx.listener(|composer, _, _, cx| composer.choose_folder(cx))),
                )
        });
        Self::with_menu(button, list)
    }

    /// The driver chip: Session, or the picked workflow, and the list of both
    /// while open.
    fn driver_chip(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
        let open = self.menu == Some(Menu::Driver);
        let picked = self.picked_workflow();
        let (label, marked) = match (&self.driver, picked) {
            (None, _) => ("Session".to_string(), Some("session".to_string())),
            (Some(_), Some(one)) => (
                one.name.clone().unwrap_or_else(|| one.id.clone()),
                Some(one.id.clone()),
            ),
            (Some(lost), None) => (lost.clone(), None),
        };
        let button = chip("composer-driver-chip", open, theme)
            .child(glyph("icons/workflow.svg", theme.text_2))
            .when(self.lost_driver().is_some(), |chip| {
                chip.child(Led::new(Tone::Failed).theme(theme.clone()))
            })
            .child(label)
            .children(marked.map(|id| mark(format!("composer-driver-picked-{id}"))))
            .on_click(cx.listener(|composer, _, _, cx| composer.toggle_menu(Menu::Driver, cx)));
        let list = open.then(|| {
            let session = option(
                "composer-driver-session",
                "composer-driver-session".into(),
                self.driver.is_none(),
                theme,
            )
            .child(described(
                "Session".to_string(),
                "The agent does the work itself, in one chat.",
                theme.text_3,
            ))
            .on_click(cx.listener(|composer, _, _, cx| composer.pick_driver(None, cx)));
            let workflows = self.workflows.iter().enumerate().map(|(at, one)| {
                let id = one.id.clone();
                let name = one.name.clone().unwrap_or_else(|| one.id.clone());
                let (about, color) = match &one.error {
                    Some(error) => (format!("Can't be used: {error}"), theme.failed),
                    None => (
                        "The workflow's steps do the work.".to_string(),
                        theme.text_3,
                    ),
                };
                let selector = format!("composer-error-{}", one.id);
                let about = described(name, about, color)
                    .when(one.error.is_some(), |text| text.child(mark(selector)));
                option(
                    ("composer-driver", at),
                    format!("composer-driver-{id}"),
                    self.driver.as_ref() == Some(&one.id),
                    theme,
                )
                .child(about)
                .on_click(cx.listener(move |composer, _, _, cx| {
                    composer.pick_driver(Some(id.clone()), cx);
                }))
                .into_any_element()
            });
            let workflows: Vec<AnyElement> = workflows.collect();
            Self::menu_box("composer-drivers", theme)
                .child(session)
                .children(workflows)
        });
        Self::with_menu(button, list)
    }

    /// Auto unless the person picks another; picking the pick again takes it
    /// back, and the daemon's default, Auto, holds.
    fn autonomy_chip(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
        let choices = [
            (
                Autonomy::Manual,
                "manual",
                "Manual",
                "Asks for every permission no rule allows.",
            ),
            (
                Autonomy::Auto,
                "auto",
                "Auto",
                "The harness decides what is safe.",
            ),
            (
                Autonomy::Bypass,
                "bypass",
                "Bypass",
                "Allows everything no rule denies.",
            ),
        ];
        let shown = self.autonomy.unwrap_or(Autonomy::Auto);
        let open = self.menu == Some(Menu::Autonomy);
        let button = chip("composer-autonomy-chip", open, theme)
            .child(glyph("icons/shield.svg", theme.text_2))
            .children(
                choices
                    .iter()
                    .filter(|(autonomy, ..)| *autonomy == shown)
                    .flat_map(|(_, slug, label, _)| {
                        [
                            div().child(format!("Autonomy: {label}")),
                            mark(format!("composer-autonomy-picked-{slug}")),
                        ]
                    }),
            )
            .on_click(cx.listener(|composer, _, _, cx| composer.toggle_menu(Menu::Autonomy, cx)));
        let list = open.then(|| {
            let options = choices.map(|(autonomy, slug, label, about)| {
                option(
                    ("composer-autonomy", autonomy as usize),
                    format!("composer-autonomy-{slug}"),
                    autonomy == shown,
                    theme,
                )
                .child(described(label.to_string(), about, theme.text_3))
                .on_click(cx.listener(move |composer, _, _, cx| {
                    if composer.starting {
                        return;
                    }
                    composer.autonomy = (composer.autonomy != Some(autonomy)).then_some(autonomy);
                    composer.close_menu(cx);
                }))
            });
            Self::menu_box("composer-autonomies", theme).children(options)
        });
        Self::with_menu(button, list)
    }

    /// The name and branch, under the chips while More is open.
    fn fields(&self, theme: &Theme) -> Div {
        let field = |label: &'static str, selector: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap(px(SPACE_2))
                .child(
                    typeset(div(), pb_theme::EYEBROW)
                        .text_color(theme.text_3)
                        .child(label),
                )
                .child(
                    div()
                        .debug_selector(|| selector.to_string())
                        .flex_1()
                        .child(Input::new(input).readonly(self.starting)),
                )
        };
        div()
            .flex()
            .gap(px(SPACE_4))
            .px(px(SPACE_3))
            .pb(px(SPACE_3))
            .child(field("NAME", "composer-name", &self.name))
            .child(field("BRANCH", "composer-branch", &self.branch))
    }

    /// The brief, with everything else about the patch as chips under it.
    fn brief_box(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
        let more = chip("composer-more", false, theme)
            .text_color(theme.text_2)
            .child(if self.more { "More ▴" } else { "More ▾" })
            .on_click(cx.listener(|composer, _, _, cx| composer.toggle_more(cx)));
        let label = if self.starting {
            "Starting…"
        } else {
            "Start"
        };
        let start = div()
            .id("composer-start")
            .debug_selector(|| "composer-start".to_string())
            .on_click(cx.listener(|composer, _, _, cx| composer.start(cx)))
            .child(
                Key::new(label)
                    .hint("⌘↵")
                    .filled(true)
                    .disabled(!self.can_start(cx))
                    .theme(theme.clone()),
            );
        let chips = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(SPACE_2))
            .px(px(SPACE_3))
            .py(px(SPACE_2))
            .border_t_1()
            .border_color(theme.line)
            .child(self.repo_chip(theme, cx))
            .child(self.driver_chip(theme, cx))
            .child(self.autonomy_chip(theme, cx))
            .child(more)
            .child(div().flex_1())
            .child(start);
        div()
            .flex()
            .flex_col()
            .rounded(px(pb_theme::RADIUS_2))
            .border_1()
            .border_color(theme.line_strong)
            .bg(theme.bg_panel)
            .child(
                typeset(div(), pb_theme::EYEBROW)
                    .px(px(SPACE_3))
                    .pt(px(SPACE_3))
                    .text_color(theme.text_3)
                    .child("BRIEF"),
            )
            .child(
                div().debug_selector(|| "composer-brief".to_string()).child(
                    Textarea::new(&self.brief)
                        .appearance(false)
                        .readonly(self.starting),
                ),
            )
            .child(chips)
            .when(self.more, |frame| frame.child(self.fields(theme)))
    }

    /// What is wrong, or worth knowing, about the draft as it stands.
    fn notes(&self, theme: &Theme, cx: &App) -> Div {
        let lost = self.lost_driver().map(|lost| {
            line(
                theme.failed,
                "composer-driver-lost".into(),
                format!("{lost} can't be used any more. Pick a driver."),
            )
        });
        let warnings = self
            .picked_workflow()
            .filter(|one| !one.warnings.is_empty())
            .map(|one| {
                div()
                    .debug_selector(|| "composer-warnings".to_string())
                    .children(one.warnings.iter().map(|warning| {
                        typeset(div(), pb_theme::SMALL)
                            .text_color(theme.text_2)
                            .child(warning.clone())
                    }))
            });
        let unlisted = self
            .unlisted
            .clone()
            .map(|why| line(theme.failed, "composer-unlisted".into(), why));
        let why = self.why.clone().map(|why| {
            let selector = format!("composer-why-{why}");
            line(theme.failed, selector, why)
        });
        let away = (!self.connected(cx)).then(|| {
            line(
                theme.text_2,
                "composer-away".into(),
                "The daemon can't be reached. Start works once it is back.",
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(SPACE_1))
            .children(lost)
            .children(warnings)
            .children(unlisted)
            .children(why)
            .children(away)
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = self.theme.clone().unwrap_or_else(|| tokens(cx));
        let tabs = div()
            .flex_none()
            .flex()
            .h(px(pb_theme::SIZE_ROW))
            .bg(theme.bg_panel)
            .border_b_1()
            .border_color(theme.line)
            .child(
                typeset(div(), pb_theme::SMALL_STRONG)
                    .debug_selector(|| "composer-tab".to_string())
                    .flex()
                    .items_center()
                    .gap(px(SPACE_2))
                    .px(px(SPACE_3))
                    .bg(theme.bg_ground)
                    .border_r_1()
                    .border_color(theme.line)
                    .child("New patch")
                    .child(
                        typeset(div(), pb_theme::MONO_XS)
                            .text_color(theme.text_3)
                            .child("draft"),
                    ),
            );
        let heading = div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap(px(SPACE_3))
            .child(typeset(div(), pb_theme::HEADING).child("New patch"))
            .child(line(
                theme.text_3,
                "composer-hint".into(),
                "in its own worktree, on branch pb/<name>",
            ));
        let form = div()
            .w_full()
            .max_w(px(pb_theme::SIZE_PATCH_LIST
                + pb_theme::SIZE_ASK_RAIL
                + pb_theme::SIZE_CODE_BOX))
            .flex()
            .flex_col()
            .gap(px(SPACE_3))
            .child(heading)
            .child(self.brief_box(&theme, cx))
            .child(self.notes(&theme, cx))
            .child(line(
                theme.text_3,
                "composer-leave".into(),
                "Esc goes back to the patch you had open; the draft stays until the app quits.",
            ));
        typeset(div(), pb_theme::BODY)
            .id("composer")
            .debug_selector(|| "composer".to_string())
            .key_context("Composer")
            .track_focus(&self.focus)
            .capture_action(cx.listener(|composer, enter: &Enter, _, cx| {
                if enter.secondary {
                    cx.stop_propagation();
                    composer.start(cx);
                }
            }))
            .on_action(cx.listener(|composer, _: &Escape, _, cx| composer.escape(cx)))
            // The same keys with the focus outside the inputs.
            .on_key_down(cx.listener(|composer, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => composer.escape(cx),
                    "enter" if event.keystroke.modifiers.platform => composer.start(cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_ground)
            .text_color(theme.text_1)
            .child(tabs)
            .child(
                div()
                    .id("composer-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .items_center()
                    .p(px(SPACE_6))
                    .child(form),
            )
            .when(self.menu.is_some(), |composer| {
                composer.child(self.backdrop(window, cx))
            })
    }
}

#[cfg(test)]
mod tests;
