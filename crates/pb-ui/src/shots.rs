//! `gallery --shots`: draws gallery entries to PNG files, off-screen.
//!
//! gpui's headless context gives a test window with no platform window behind it,
//! at a fixed scale factor of 2 whatever the display, and draws its frames into a
//! Metal texture that is read back. Nothing is captured from the screen and no
//! Screen Recording permission applies, which is what lets a patch run make its
//! own screenshots. Metal and the text system want the process's main thread, so
//! this runs from the gallery binary and not from a `#[test]`.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, Context, HeadlessAppContext, IntoElement, Pixels, Render, Size, Window, div,
    prelude::*, px, size,
};
use pb_theme::Appearance;

use crate::gallery::{EntryName, Specimen, entries, pane, shot_names};
use crate::skin;

/// Every shot is this wide, in logical pixels, at the headless window's fixed
/// scale of 2, so the same code gives the same image on any display.
const SHOT_WIDTH: f32 = 1000.0;

/// A shot's height in logical pixels unless `--height` says otherwise.
pub const SHOT_HEIGHT: f32 = 700.0;

/// The tallest shot, in logical pixels: at scale 2 it is Metal's largest
/// texture, 16384 pixels; a taller window aborts the process inside Metal.
pub const MAX_SHOT_HEIGHT: f32 = 8192.0;

/// What went wrong drawing a shot.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ShotError {
    #[error(transparent)]
    Unknown(#[from] crate::gallery::UnknownEntry),
    #[error("could not open the off-screen window: {0}")]
    Window(String),
    #[error("could not draw {name} in the {theme} theme: {reason}")]
    Draw {
        name: String,
        theme: &'static str,
        reason: String,
    },
    #[error("could not write {}: {reason}", .path.display())]
    Write { path: PathBuf, reason: String },
}

/// A drawn shot: where its PNG is, and whether the entry was taller than the shot.
#[derive(Debug, Clone, PartialEq)]
pub struct Shot {
    pub path: PathBuf,
    /// The entry's height in logical pixels, when it was taller than the shot
    /// and its bottom is cut off: drawing again at this height shows it whole.
    pub cropped: Option<f32>,
}

/// The window's one view: the entry's pane in one theme, as the gallery shows it.
struct ShotView {
    render: fn(&Specimen<'_>, &mut Window, &mut App) -> AnyElement,
    state: &'static str,
    appearance: Appearance,
    /// The pane's laid-out height. The pane is at least the window's height and
    /// grows with its content, so a taller pane means the shot cuts it off.
    height: Rc<Cell<Pixels>>,
}

impl Render for ShotView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let height = self.height.clone();
        div()
            .size_full()
            .flex()
            .flex_row()
            // Not stretched, so the pane grows past the window when its entry does.
            .items_start()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(pane) = bounds.first() {
                    height.set(pane.size.height);
                }
            })
            .child(pane(self.render, self.state, self.appearance, window, cx))
    }
}

/// Draws `names` (every entry when empty) in both themes into `out`, as
/// `<entry>/<state>.<theme>.png`, each `height` logical pixels tall. Names are
/// checked before anything is drawn.
pub fn draw(names: &[String], out: &Path, height: f32) -> Result<Vec<Shot>, ShotError> {
    let shot_size = size(px(SHOT_WIDTH), px(height));
    let shots = shot_names(names)?;
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(crate::icons::Icons),
        gpui_platform::current_headless_renderer,
    );
    cx.update(gpui_component::init);
    let mut written = Vec::new();
    for shot in &shots {
        for appearance in [Appearance::Dark, Appearance::Light] {
            written.push(draw_one(&mut cx, shot, appearance, out, shot_size)?);
        }
    }
    Ok(written)
}

fn draw_one(
    cx: &mut HeadlessAppContext,
    shot: &EntryName,
    appearance: Appearance,
    out: &Path,
    shot_size: Size<Pixels>,
) -> Result<Shot, ShotError> {
    let theme = match appearance {
        Appearance::Dark => "dark",
        _ => "light",
    };
    let name = format!("{}/{}", shot.slug(), shot.state());
    let failed = |reason: String| ShotError::Draw {
        name: name.clone(),
        theme,
        reason,
    };
    let Some(entry) = entries()
        .into_iter()
        .find(|entry| entry.slug == shot.slug())
    else {
        return Err(failed("the entry is gone".into()));
    };
    cx.update(|cx| skin::set(cx, appearance));
    let (render, state) = (entry.render, shot.state());
    let height = Rc::new(Cell::new(px(0.0)));
    let pane_height = height.clone();
    let window = cx
        .open_window(shot_size, |_, cx| {
            cx.new(|_| ShotView {
                render,
                state,
                appearance,
                height: pane_height,
            })
        })
        .map_err(|error| ShotError::Window(error.to_string()))?;
    // Let the view settle, then draw the frame that is read back.
    cx.run_until_parked();
    let image = cx
        .update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            let image = window.render_to_image();
            window.remove_window();
            image
        })
        .map_err(|error| failed(error.to_string()))?
        .map_err(|error| failed(error.to_string()))?;

    let path = out
        .join(shot.slug())
        .join(format!("{}.{theme}.png", shot.state()));
    let write = |path: &Path| -> Result<(), String> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
        }
        image.save(path).map_err(|error| error.to_string())
    };
    write(&path).map_err(|reason| ShotError::Write {
        path: path.clone(),
        reason,
    })?;
    let height = height.get();
    Ok(Shot {
        path,
        cropped: (height > shot_size.height).then(|| f32::from(height)),
    })
}
