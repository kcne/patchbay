//! `gallery --shots`: draws gallery entries to PNG files, off-screen.
//!
//! The window is real but sits outside every display, and its frame is read back
//! from a Metal texture, so nothing is captured from the screen and no Screen
//! Recording permission applies. That is what lets a patch run make its own
//! screenshots. Window creation must happen on the process's main thread, so this
//! runs from the gallery binary and not from a `#[test]`.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, Context, IntoElement, Pixels, Render, Size, VisualTestAppContext, Window, div,
    prelude::*, px, size,
};
use pb_theme::Appearance;

use crate::gallery::{EntryName, Specimen, entries, pane, shot_names};
use crate::skin;

/// Every shot is drawn at this size, so the same code gives the same image.
const SHOT_SIZE: Size<Pixels> = size(px(1000.0), px(700.0));

/// What went wrong drawing a shot.
#[derive(Debug, thiserror::Error)]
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

/// The window's one view: the entry's pane in one theme, as the gallery shows it.
struct ShotView {
    render: fn(&Specimen<'_>, &mut Window, &mut App) -> AnyElement,
    state: &'static str,
    appearance: Appearance,
}

impl Render for ShotView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div().size_full().flex().flex_row().child(pane(
            self.render,
            self.state,
            self.appearance,
            window,
            cx,
        ))
    }
}

/// Draws `names` (every entry when empty) in both themes into `out`, as
/// `<entry>/<state>.<theme>.png`. Names are checked before anything is drawn.
pub fn draw(names: &[String], out: &Path) -> Result<Vec<PathBuf>, ShotError> {
    let shots = shot_names(names)?;
    let mut cx = VisualTestAppContext::new(gpui_platform::current_platform(false));
    cx.update(gpui_component::init);
    let mut written = Vec::new();
    for shot in &shots {
        for appearance in [Appearance::Dark, Appearance::Light] {
            written.push(draw_one(&mut cx, shot, appearance, out)?);
        }
    }
    Ok(written)
}

fn draw_one(
    cx: &mut VisualTestAppContext,
    shot: &EntryName,
    appearance: Appearance,
    out: &Path,
) -> Result<PathBuf, ShotError> {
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
    let window = cx
        .open_offscreen_window(SHOT_SIZE, |_, cx| {
            cx.new(|_| ShotView {
                render,
                state,
                appearance,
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
    Ok(path)
}
