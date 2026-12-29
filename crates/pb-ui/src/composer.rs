//! The new-patch composer: repo, brief, driver and autonomy, in the middle pane
//! (D55). It holds the draft, which lasts until the patch starts or the app quits.

use gpui::{
    AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    PathPromptOptions, Render, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{
    Enter, Escape, Input, InputEvent, InputState, Textarea, TextareaState,
};
use pb_proto::{Autonomy, Method, PatchStart, WorkflowEntry};
use pb_theme::{SPACE_1, SPACE_2, SPACE_3, SPACE_4, SPACE_6, SPACE_8, TextStyle, Theme};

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

pub(crate) struct Composer {
    store: Entity<Store>,
    brief: Entity<TextareaState>,
    name: Entity<InputState>,
    branch: Entity<InputState>,
    repo: Option<String>,
    /// Folders picked in the macOS picker, newest first.
    chosen: Vec<String>,
    repos_open: bool,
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
            repos_open: false,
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

    fn pick_repo(&mut self, repo: String, cx: &mut Context<'_, Self>) {
        if self.starting {
            return;
        }
        self.repos_open = false;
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
        self.repos_open = false;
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

/// One segment of a choice: raised when picked.
fn segment(
    id: impl Into<ElementId>,
    selector: String,
    picked: bool,
    theme: &Theme,
) -> Stateful<Div> {
    clickable(id, selector, pb_theme::LABEL, theme)
        .border_1()
        .border_color(theme.line_strong)
        .text_color(if picked { theme.text_1 } else { theme.text_2 })
        .when(picked, |segment| segment.bg(theme.bg_raised))
}

/// The word in the left column of a row.
fn row(theme: &Theme, label: &'static str, content: impl IntoElement) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(SPACE_3))
        .child(
            typeset(div(), pb_theme::EYEBROW)
                .flex_none()
                .w(px(SPACE_8 * 3.0))
                .h(px(pb_theme::SIZE_CONTROL))
                .flex()
                .items_center()
                .text_color(theme.text_3)
                .child(label.to_uppercase()),
        )
        .child(div().flex_1().min_w_0().child(content))
}

fn line(theme_color: gpui::Hsla, selector: String, text: impl Into<SharedString>) -> Div {
    typeset(div(), pb_theme::SMALL)
        .debug_selector(|| selector)
        .text_color(theme_color)
        .child(text.into())
}

impl Composer {
    /// The repo button, and its list while open.
    fn repo_row(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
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
        let button = clickable(
            "composer-repo",
            "composer-repo".into(),
            pb_theme::LABEL,
            theme,
        )
        .border_1()
        .border_color(theme.line_strong)
        .child(picked)
        .child(div().text_color(theme.text_3).child("▾"))
        .on_click(cx.listener(|composer, _, _, cx| {
            composer.repos_open = !composer.repos_open;
            cx.notify();
        }));
        let list = self.repos_open.then(|| {
            let options = self.repos(cx).into_iter().enumerate().map(|(at, repo)| {
                let selector = format!("composer-repo-option-{at}-{repo}");
                clickable(
                    ("composer-repo-option", at),
                    selector,
                    pb_theme::BODY,
                    theme,
                )
                .child(repo_name(&repo).to_string())
                .child(
                    typeset(div(), pb_theme::MONO_XS)
                        .truncate()
                        .text_color(theme.text_3)
                        .child(repo.clone()),
                )
                .on_click(
                    cx.listener(move |composer, _, _, cx| composer.pick_repo(repo.clone(), cx)),
                )
                .into_any_element()
            });
            let options: Vec<AnyElement> = options.collect();
            div()
                .flex()
                .flex_col()
                .p(px(SPACE_1))
                .rounded(px(pb_theme::RADIUS_2))
                .border_1()
                .border_color(theme.line_strong)
                .bg(theme.bg_panel)
                .children(options)
                .child(
                    clickable(
                        "composer-choose-folder",
                        "composer-choose-folder".into(),
                        pb_theme::BODY,
                        theme,
                    )
                    .text_color(theme.text_2)
                    .child("Choose folder…")
                    .on_click(cx.listener(|composer, _, _, cx| composer.choose_folder(cx))),
                )
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(SPACE_1))
            .child(button)
            .children(list)
    }

    /// The folded name and branch.
    fn more_row(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
        let toggle = clickable(
            "composer-more",
            "composer-more".into(),
            pb_theme::LABEL,
            theme,
        )
        .text_color(theme.text_2)
        .child(if self.more { "More ▴" } else { "More ▾" })
        .child(div().text_color(theme.text_3).child("name, branch"))
        .on_click(cx.listener(|composer, _, _, cx| {
            composer.more = !composer.more;
            cx.notify();
        }));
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
            .flex_col()
            .items_start()
            .gap(px(SPACE_2))
            .child(toggle)
            .when(self.more, |more| {
                more.child(
                    div()
                        .w_full()
                        .flex()
                        .gap(px(SPACE_4))
                        .child(field("NAME", "composer-name", &self.name))
                        .child(field("BRANCH", "composer-branch", &self.branch)),
                )
            })
    }

    /// Session and the repo's workflows, with what is wrong with any of them.
    fn drivers(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
        let mark = |picked: bool, id: &str| {
            let selector = format!("composer-driver-picked-{id}");
            // Out of the flow, so picking widens no segment.
            picked.then(|| div().debug_selector(|| selector).absolute().size_0())
        };
        let session = segment(
            "composer-driver-session",
            "composer-driver-session".into(),
            self.driver.is_none(),
            theme,
        )
        .child("Session")
        .children(mark(self.driver.is_none(), "session"))
        .on_click(cx.listener(|composer, _, _, cx| composer.pick_driver(None, cx)));
        let workflows = self.workflows.iter().enumerate().map(|(at, one)| {
            let picked = self.driver.as_ref() == Some(&one.id);
            let broken = one.error.is_some();
            let id = one.id.clone();
            let label = one.name.clone().unwrap_or_else(|| one.id.clone());
            segment(
                ("composer-driver", at),
                format!("composer-driver-{id}"),
                picked,
                theme,
            )
            .when(broken, |segment| {
                segment
                    .text_color(theme.text_3)
                    .child(Led::new(Tone::Failed).theme(theme.clone()))
            })
            .child(label)
            .children(mark(picked, &one.id))
            .on_click(
                cx.listener(move |composer, _, _, cx| composer.pick_driver(Some(id.clone()), cx)),
            )
            .into_any_element()
        });
        let workflows: Vec<AnyElement> = workflows.collect();
        let about = match (&self.driver, self.lost_driver()) {
            (None, _) => line(
                theme.text_2,
                "composer-about".into(),
                "The agent does the work itself, in one chat.",
            ),
            (Some(_), None) => line(
                theme.text_2,
                "composer-about".into(),
                "The workflow's steps do the work.",
            ),
            (Some(_), Some(lost)) => line(
                theme.failed,
                "composer-driver-lost".into(),
                format!("{lost} can't be used any more. Pick a driver."),
            ),
        };
        let errors = self.workflows.iter().filter_map(|one| {
            let error = one.error.as_ref()?;
            Some(line(
                theme.failed,
                format!("composer-error-{}", one.id),
                format!("{} can't start: {error}", one.id),
            ))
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
        div()
            .flex()
            .flex_col()
            .gap(px(SPACE_1))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(SPACE_1))
                    .child(session)
                    .children(workflows),
            )
            .child(about)
            .children(warnings)
            .children(errors)
            .children(
                self.unlisted
                    .clone()
                    .map(|why| line(theme.failed, "composer-unlisted".into(), why)),
            )
    }

    /// Manual, Auto and Bypass; a second click takes the pick back.
    fn autonomy_row(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
        let choices = [
            (Autonomy::Manual, "manual", "Manual"),
            (Autonomy::Auto, "auto", "Auto"),
            (Autonomy::Bypass, "bypass", "Bypass"),
        ];
        let segments = choices.map(|(autonomy, slug, label)| {
            let selector = format!("composer-autonomy-{slug}");
            segment(
                ("composer-autonomy", autonomy as usize),
                selector,
                self.autonomy == Some(autonomy),
                theme,
            )
            .child(label)
            .on_click(cx.listener(move |composer, _, _, cx| {
                if composer.starting {
                    return;
                }
                composer.autonomy = (composer.autonomy != Some(autonomy)).then_some(autonomy);
                cx.notify();
            }))
        });
        let about = match self.autonomy {
            None => "The daemon's default.",
            Some(Autonomy::Manual) => "Asks for every permission no rule allows.",
            Some(Autonomy::Bypass) => "Allows everything no rule denies.",
            Some(_) => "The harness decides what is safe.",
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(SPACE_3))
            .child(div().flex().gap(px(SPACE_1)).children(segments))
            .child(line(theme.text_2, "composer-autonomy-about".into(), about))
    }

    /// The refusal or that the daemon is away, and the Cancel and Start keys.
    fn start_row(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> Div {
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
        let label = if self.starting {
            "Starting…"
        } else {
            "Start"
        };
        let cancel = div()
            .id("composer-cancel")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerEvent::Leave)))
            .child(Key::new("Cancel").hint("esc").theme(theme.clone()));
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
        div()
            .flex()
            .items_center()
            .gap(px(SPACE_2))
            .child(div().flex_1().min_w_0().children(why).children(away))
            .child(cancel)
            .child(start)
    }
}

impl Render for Composer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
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
                "The brief is the first message.",
            ));
        let how = div()
            .flex()
            .flex_col()
            .gap(px(SPACE_3))
            .p(px(SPACE_4))
            .rounded(px(pb_theme::RADIUS_1))
            .border_1()
            .border_color(theme.line)
            .child(row(&theme, "Driver", self.drivers(&theme, cx)))
            .child(row(&theme, "Autonomy", self.autonomy_row(&theme, cx)));
        let form = div()
            .w_full()
            .max_w(px(pb_theme::SIZE_PATCH_LIST
                + pb_theme::SIZE_ASK_RAIL
                + pb_theme::SIZE_CODE_BOX))
            .flex()
            .flex_col()
            .gap(px(SPACE_3))
            .child(heading)
            .child(self.repo_row(&theme, cx))
            .child(self.more_row(&theme, cx))
            .child(
                div()
                    .debug_selector(|| "composer-brief".to_string())
                    .child(Textarea::new(&self.brief).readonly(self.starting)),
            )
            .child(how)
            .child(self.start_row(&theme, cx));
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
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(ComposerEvent::Leave)))
            // The same keys with the focus outside the inputs.
            .on_key_down(cx.listener(|composer, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => cx.emit(ComposerEvent::Leave),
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
    }
}

#[cfg(test)]
mod tests;
