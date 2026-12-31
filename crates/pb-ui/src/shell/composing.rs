//! The composer in the middle pane's place: opening it, leaving it, and what
//! the daemon says about its calls.

use gpui::{AppContext as _, Context, Focusable as _, Window};
use pb_proto::{Method, PatchId, WorkflowEntry};

use super::Shell;
use crate::composer::{Composer, ComposerEvent};
use crate::layout::Kind;

impl Shell {
    /// ⌘N: the middle pane becomes the composer, with the draft as it was left.
    pub(super) fn new_patch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // A dialog keeps the keys.
        if self.sheet.is_some() {
            return;
        }
        self.close_queue(window, cx);
        self.close_search(window, cx);
        // The composer takes the patch page's place, so one has to be in front.
        let place = match self.dock.main_page() {
            Some(page) => page.id.clone(),
            None => self.add_widget(Kind::PatchPage, window, cx),
        };
        self.bring_forward(&place, window, cx);
        let composer = match &self.composer {
            Some(composer) => composer.clone(),
            None => {
                let (store, last) = (self.store.clone(), self.last_repo.clone());
                let composer = cx.new(|cx| Composer::new(store, last, window, cx));
                cx.subscribe_in(
                    &composer,
                    window,
                    |shell, _, event: &ComposerEvent, window, cx| match event {
                        ComposerEvent::Send(call) => shell.command(call.clone()),
                        ComposerEvent::Leave => {
                            shell.leave_composer(cx);
                            let back = shell.composer_back.take();
                            window.focus(&back.unwrap_or_else(|| shell.focus.clone()), cx);
                        }
                    },
                )
                .detach();
                self.composer = Some(composer.clone());
                composer
            }
        };
        if !self.composing {
            self.composer_back = window.focused(cx);
            self.composing = true;
            if let Some(pane) = self.session_pane() {
                pane.update(cx, |pane, _| pane.hidden());
            }
            composer.update(cx, |composer, cx| composer.reload(cx));
        }
        let focus = composer.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// The patch page comes back; the draft stays.
    pub(crate) fn leave_composer(&mut self, cx: &mut Context<'_, Self>) {
        if self.composing {
            self.composing = false;
            // A list doesn't outlive what it was opened on.
            if let Some(composer) = &self.composer {
                composer.update(cx, |composer, cx| composer.close_menu(cx));
            }
            cx.notify();
        }
    }

    pub(super) fn workflows_listed(
        &mut self,
        repo: &str,
        result: Result<Vec<WorkflowEntry>, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(sheet) = &self.sheet {
            sheet.update(cx, |sheet, cx| sheet.listed(repo, result.clone(), cx));
        }
        if let Some(composer) = &self.composer {
            composer.update(cx, |composer, cx| composer.listed(repo, result, cx));
        }
    }

    /// The daemon refused one of the composer's calls.
    pub(super) fn composer_refused(
        &mut self,
        call: &Method,
        why: String,
        cx: &mut Context<'_, Self>,
    ) {
        match call {
            Method::WorkflowList { repo } => self.workflows_listed(repo, Err(why), cx),
            _ => {
                // Out of sight, the composer can't say it.
                if !self.composing {
                    self.dock.notice = Some(format!("The patch didn't start: {why}"));
                }
                if let Some(composer) = &self.composer {
                    composer.update(cx, |composer, cx| composer.refused(why, cx));
                }
                cx.notify();
            }
        }
    }

    /// The draft became `patch`. A person still on it goes to the patch's
    /// Conductor; one who left stays where they are.
    pub(super) fn patch_started(&mut self, patch: PatchId, cx: &mut Context<'_, Self>) {
        let Some(composer) = self.composer.take() else {
            return;
        };
        self.last_repo = composer.read(cx).repo().map(str::to_string);
        if self.composing {
            self.composing = false;
            self.composer_back = None;
            self.pick(patch, cx);
            self.tabs
                .entry((None, patch))
                .or_default()
                .await_conductor();
            self.sync_pane(cx);
        }
        cx.notify();
    }
}
