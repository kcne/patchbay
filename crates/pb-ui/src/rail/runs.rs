//! What the rail says about the picked patch: its facts and its runs.

use std::cmp::Reverse;

use gpui::{
    AnyElement, ClickEvent, Context, Div, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, px,
};
use pb_proto::{PatchId, PatchSummary, PatchView, RunKey, RunState, RunView, StepId};
use pb_theme::Theme;

use super::{AskRail, RailEvent};
use crate::components::{Key, Led, Tone};
use crate::graph::run_tone;
use crate::page::duration_text;
use crate::skin::typeset;

/// The facts of a patch the rail shows under the ask card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatchFacts {
    pub(crate) workdir: String,
    pub(crate) branch: String,
    /// The brief's first line.
    pub(crate) brief: String,
}

/// The facts the Patch section shows for `summary`.
pub(crate) fn patch_facts(summary: &PatchSummary) -> PatchFacts {
    PatchFacts {
        workdir: summary.workdir.clone(),
        branch: summary.branch.clone(),
        brief: summary.brief.lines().next().unwrap_or_default().to_string(),
    }
}

/// One run as the Runs section lists it: its step and view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunRow {
    pub(crate) step: StepId,
    pub(crate) run: RunView,
}

/// What one row of the Runs section says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunLine {
    pub(crate) step: StepId,
    pub(crate) key: String,
    pub(crate) tone: Tone,
    /// The outcome's name; none while the run has none.
    pub(crate) outcome: Option<String>,
    pub(crate) time: Option<String>,
    /// The run itself once done, which the review page can show.
    pub done: Option<RunKey>,
}

/// The patch's runs, newest first: a run never started comes first, then by
/// start (by end for one closed before it started), later run keys first.
pub(crate) fn runs_newest_first(view: &PatchView) -> Vec<RunRow> {
    let mut rows: Vec<RunRow> = view
        .steps
        .iter()
        .flat_map(|step| {
            step.runs.iter().map(|run| RunRow {
                step: step.id.clone(),
                run: run.clone(),
            })
        })
        .collect();
    rows.sort_by_key(|row| {
        let at = row
            .run
            .started
            .or(row.run.ended)
            .map(|time| time.as_second());
        // `None` sorts before `Some`, and the reversed time puts it first.
        let n = row.run.key.path.last().map(|segment| segment.n);
        (at.map(Reverse), Reverse(n), row.step.clone())
    });
    rows
}

/// A run's time text at `now_second`: elapsed while it has a start and no
/// end, the duration once ended, none without a start.
pub(crate) fn run_time(run: &RunView, now_second: i64) -> Option<String> {
    let started = run.started?.as_second();
    let end = run.ended.map_or(now_second, |ended| ended.as_second());
    Some(duration_text(end - started))
}

/// The rows of the Runs section at `now_second`.
pub(crate) fn run_lines(view: &PatchView, now_second: i64) -> Vec<RunLine> {
    runs_newest_first(view)
        .into_iter()
        .map(|row| RunLine {
            time: run_time(&row.run, now_second),
            tone: run_tone(&row.run),
            outcome: row.run.outcome.as_ref().map(ToString::to_string),
            key: row.run.key.to_string(),
            done: (row.run.state == RunState::Done).then(|| row.run.key.clone()),
            step: row.step,
        })
        .collect()
}

/// Whether a shown run is running its clock: it has a start and no end.
pub(crate) fn has_live_clock(view: &PatchView) -> bool {
    view.steps
        .iter()
        .flat_map(|step| &step.runs)
        .any(|run| run.started.is_some() && run.ended.is_none())
}

fn section(name: &'static str, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(pb_theme::SPACE_1))
        .p(px(pb_theme::SPACE_3))
        .child(
            typeset(div(), pb_theme::EYEBROW)
                .text_color(theme.text_3)
                .child(name.to_uppercase()),
        )
}

/// The Patch section: where the patch lives and what it was asked.
pub(super) fn patch_section(facts: &PatchFacts, theme: &Theme) -> AnyElement {
    let fact = |name: &'static str, value: &str, mono: bool| {
        let text = if mono {
            typeset(div(), pb_theme::MONO_XS)
        } else {
            typeset(div(), pb_theme::SMALL)
        };
        div()
            .debug_selector(move || format!("rail-fact-{name}"))
            .flex()
            .gap(px(pb_theme::SPACE_2))
            .child(
                typeset(div(), pb_theme::SMALL)
                    .w(px(pb_theme::SPACE_8 * 2.0))
                    .flex_none()
                    .text_color(theme.text_3)
                    .child(name),
            )
            .child(
                text.min_w_0()
                    .truncate()
                    .text_color(theme.text_1)
                    .child(value.to_string()),
            )
    };
    section("Patch", theme)
        .debug_selector(|| "rail-patch".to_string())
        .child(fact("workdir", &facts.workdir, true))
        .child(fact("branch", &facts.branch, true))
        .child(fact("brief", &facts.brief, false))
        .into_any_element()
}

/// The Runs section: every run, newest first; a click picks its step.
/// The key on a done run's row; the row itself still picks the step.
fn review_key(
    patch: PatchId,
    run: RunKey,
    theme: &Theme,
    cx: &mut Context<'_, AskRail>,
) -> AnyElement {
    let name = format!("rail-run-review-{run}");
    let selector = name.clone();
    div()
        .id(SharedString::from(name))
        .debug_selector(move || selector)
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            cx.emit(RailEvent::Review(patch, run.clone()));
        }))
        .child(Key::new("Review").theme(theme.clone()))
        .into_any_element()
}

pub(super) fn runs_section(
    patch: Option<PatchId>,
    lines: &[RunLine],
    theme: &Theme,
    cx: &mut Context<'_, AskRail>,
) -> AnyElement {
    let mut runs = section("Runs", theme).debug_selector(|| "rail-runs".to_string());
    if lines.is_empty() {
        runs = runs.child(
            typeset(div(), pb_theme::SMALL)
                .debug_selector(|| "rail-runs-none".to_string())
                .text_color(theme.text_3)
                .child("No runs yet"),
        );
    }
    for line in lines {
        let step = line.step.clone();
        let key = line.key.clone();
        runs = runs.child(
            div()
                .id(SharedString::from(format!("rail-run-{key}")))
                .debug_selector(move || format!("rail-run-{key}"))
                .flex()
                .items_center()
                .gap(px(pb_theme::SPACE_2))
                .rounded(px(pb_theme::RADIUS_1))
                .hover(|row| row.bg(theme.bg_hover))
                .cursor_pointer()
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(RailEvent::PickStep(step.clone()));
                }))
                .child(Led::new(line.tone).theme(theme.clone()))
                .child(
                    typeset(div(), pb_theme::MONO_XS)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.text_1)
                        .child(line.key.clone()),
                )
                .children(line.outcome.clone().map(|outcome| {
                    typeset(div(), pb_theme::SMALL)
                        .text_color(theme.text_3)
                        .child(outcome)
                }))
                .children(line.time.clone().map(|time| {
                    typeset(div(), pb_theme::MONO_XS)
                        .text_color(theme.text_2)
                        .child(time)
                }))
                .children(
                    line.done
                        .clone()
                        .zip(patch)
                        .map(|(run, patch)| review_key(patch, run, theme, cx)),
                ),
        );
    }
    runs.into_any_element()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn run(started: Option<&str>, ended: Option<&str>) -> RunView {
        serde_json::from_value(json!({
            "key": "p1/impl#1", "state": "live", "outcome": null, "runs_used": 1,
            "terminal": null, "handoff": false, "started": started, "ended": ended,
        }))
        .expect("a run view")
    }

    const T100: &str = "1970-01-01T00:01:40Z";
    const T160: &str = "1970-01-01T00:02:40Z";

    #[test]
    fn a_run_without_a_start_has_no_time() {
        assert_eq!(run_time(&run(None, Some(T160)), 1000), None);
        assert_eq!(run_time(&run(None, None), 1000), None);
    }

    #[test]
    fn a_live_run_shows_the_time_since_its_start() {
        assert_eq!(
            run_time(&run(Some(T100), None), 145).as_deref(),
            Some("45s")
        );
    }

    #[test]
    fn an_ended_run_shows_its_duration_whatever_the_clock() {
        assert_eq!(
            run_time(&run(Some(T100), Some(T160)), 99_999).as_deref(),
            Some("1m")
        );
    }
}
