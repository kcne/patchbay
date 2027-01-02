//! `gallery --bench`: how long the app's window takes to draw one tick of a
//! running patch's spinner, off-screen, by the number of patch rows. A frame
//! has 50 ms at the spinner's 20 fps.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, HeadlessAppContext};
use pb_proto::PatchSummary;

use crate::shell::Shell;
use crate::store::Heard;
use crate::{skin, window};

/// Ticks drawn before the timed ones, so caches are warm.
const WARMUP: usize = 5;
/// Ticks timed; the median is reported.
const TICKS: usize = 40;
/// A little over the spinner's 50 ms frame interval, so each step fires one.
const TICK: Duration = Duration::from_millis(60);

/// `rows` patches of one repo, the newest (drawn on top) running.
fn patches(rows: u32) -> Result<Vec<PatchSummary>, serde_json::Error> {
    (1..=rows)
        .map(|n| {
            let status = if n == rows { "running" } else { "finished" };
            serde_json::from_value(serde_json::json!({
                "id": format!("00000000-0000-0000-0000-{n:012x}"),
                "name": format!("patch-{n}"),
                "brief": "",
                "repo": "/work/patchbay",
                "workdir": format!("/work/patchbay/.worktrees/{n}"),
                "branch": format!("pb/{n}"),
                "step": null,
                "run_state": null,
                "open_asks": 0,
                "status": status,
                "status_since": format!("2026-11-02T10:{:02}:{:02}Z", n / 60 % 60, n % 60),
            }))
        })
        .collect()
}

/// The median time of one spinner tick with `rows` patch rows in the list.
pub fn spinner_tick(rows: u32) -> Result<Duration, Box<dyn std::error::Error>> {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(crate::icons::Icons),
        gpui_platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui_component::init(cx);
        skin::set(cx, pb_theme::Appearance::Dark);
        crate::shell::bind_keys(cx);
    });
    let (tell, heard) = mpsc::channel();
    tell.send(Heard::Patches(patches(rows)?))?;
    let window = cx.open_window(window::OPEN_SIZE, |window, cx| {
        cx.new(|cx| Shell::build(window, cx, heard, None, None))
    })?;
    // The shell hears its channel on a 50 ms poll.
    cx.advance_clock(TICK);
    cx.run_until_parked();

    let mut times = Vec::with_capacity(TICKS);
    for tick in 0..WARMUP + TICKS {
        let start = Instant::now();
        cx.advance_clock(TICK);
        cx.run_until_parked();
        if tick >= WARMUP {
            times.push(start.elapsed());
        }
    }
    cx.update_window(window.into(), |_, window, _| window.remove_window())?;
    times.sort();
    Ok(times[TICKS / 2])
}
