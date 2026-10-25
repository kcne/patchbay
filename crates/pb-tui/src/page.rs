//! A patch's page: its steps, runs and open asks, one row picked.

use std::cell::Cell;

use pb_proto::{
    AskId, AskView, PatchId, PatchStatus, PatchSummary, PatchView, RunKey, RunState, RunView,
    StepView,
};

/// A patch's page: its id, the last view heard, and the row picked.
pub(crate) struct PatchPage {
    pub(crate) patch: PatchId,
    pub(crate) view: Option<PatchView>,
    /// Which pickable row (a run or an ask) is picked.
    pick: usize,
    /// The picked row's id, so a newer view keeps the pick on the same run
    /// or ask when rows come or go above it.
    picked_id: Option<RowId>,
    /// Whether the person picked a row; until then the pick follows the
    /// run working now.
    picked_by_hand: bool,
    /// Which tab the middle column shows.
    pub(crate) tab: Tab,
    /// Whether the output pane shows the newest line.
    pub(crate) following: bool,
    /// Lines scrolled back from the newest.
    pub(crate) offset: usize,
    /// Rows the output pane had when last drawn, so scrolling stops at the top.
    pub(crate) output_height: Cell<usize>,
    /// Whether the `patch:<id>` subscribe is still to go out: the page is
    /// new, or the subscribe was lost to a broken connection.
    pub(crate) resubscribe: bool,
}

/// What the middle column shows of the picked patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    /// Its steps, runs, edges and asks; the keys move the pick.
    Patch,
    /// The picked run's output; the keys scroll it.
    Output,
}

impl Tab {
    pub(crate) fn other(self) -> Self {
        match self {
            Tab::Patch => Tab::Output,
            Tab::Output => Tab::Patch,
        }
    }
}

/// What a pickable row is, whatever its place on the page.
#[derive(Debug, Clone, PartialEq)]
enum RowId {
    Run(RunKey),
    Ask(AskId),
}

/// One row of the page, in the order the page lists them.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Row<'a> {
    Step(&'a StepView),
    Run(&'a RunView),
    Ask(&'a AskView),
}

impl Row<'_> {
    /// Runs and asks can be picked; steps only head their runs.
    fn pickable(&self) -> bool {
        !matches!(self, Row::Step(_))
    }

    fn id(&self) -> Option<RowId> {
        match self {
            Row::Step(_) => None,
            Row::Run(run) => Some(RowId::Run(run.key.clone())),
            Row::Ask(ask) => Some(RowId::Ask(ask.id)),
        }
    }
}

impl PatchPage {
    pub(crate) fn new(patch: PatchId) -> Self {
        Self {
            patch,
            view: None,
            pick: 0,
            picked_id: None,
            picked_by_hand: false,
            tab: Tab::Output,
            following: true,
            offset: 0,
            output_height: Cell::new(0),
            resubscribe: true,
        }
    }

    /// Takes a newer view. Until the person picks a row, the pick goes to the
    /// live run, else the newest run; after, it stays on the same run or ask,
    /// or on the nearest row when that one is gone.
    pub(crate) fn hear(&mut self, view: PatchView) {
        self.view = Some(view);
        let ids = self.pickable_ids();
        let same = self
            .picked_id
            .as_ref()
            .and_then(|id| ids.iter().position(|other| other == id));
        let working = (!self.picked_by_hand).then(|| self.working_run()).flatten();
        self.pick = working
            .or(same)
            .unwrap_or_else(|| self.pick.min(ids.len().saturating_sub(1)));
        let picked_id = ids.get(self.pick).cloned();
        if picked_id != self.picked_id {
            self.follow();
        }
        self.picked_id = picked_id;
    }

    /// Drops an ask answered here before the next view says so.
    pub(crate) fn forget_ask(&mut self, ask: AskId) {
        let Some(mut view) = self.view.clone() else {
            return;
        };
        view.asks.retain(|other| other.id != ask);
        self.hear(view);
    }

    /// Takes the patches list's word on this patch: its newest summary, or
    /// closed once it is gone. The last view's steps stay.
    pub(crate) fn hear_summary(&mut self, patches: &[PatchSummary]) {
        let Some(view) = &mut self.view else { return };
        match patches.iter().find(|summary| summary.id == self.patch) {
            Some(summary) => view.summary = summary.clone(),
            None => view.summary.status = PatchStatus::Closed,
        }
    }

    /// The rows in page order: asks with no run first, then each step with
    /// its runs, an ask right under the run that raised it.
    pub(crate) fn rows(&self) -> Vec<Row<'_>> {
        let Some(view) = &self.view else {
            return Vec::new();
        };
        let raised_by_a_run = |ask: &AskView| {
            ask.run.as_ref().is_some_and(|key| {
                view.steps
                    .iter()
                    .flat_map(|step| &step.runs)
                    .any(|run| &run.key == key)
            })
        };
        let mut rows: Vec<Row<'_>> = view
            .asks
            .iter()
            .filter(|ask| !raised_by_a_run(ask))
            .map(Row::Ask)
            .collect();
        for step in &view.steps {
            rows.push(Row::Step(step));
            for run in &step.runs {
                rows.push(Row::Run(run));
                rows.extend(
                    view.asks
                        .iter()
                        .filter(|ask| ask.run.as_ref() == Some(&run.key))
                        .map(Row::Ask),
                );
            }
        }
        rows
    }

    /// Where among the pickable rows the live run is, else the newest run.
    fn working_run(&self) -> Option<usize> {
        let runs: Vec<(usize, &RunView)> = self
            .rows()
            .into_iter()
            .filter(Row::pickable)
            .enumerate()
            .filter_map(|(at, row)| match row {
                Row::Run(run) => Some((at, run)),
                _ => None,
            })
            .collect();
        runs.iter()
            .rev()
            .find(|(_, run)| run.state == RunState::Live)
            .or(runs.last())
            .map(|(at, _)| *at)
    }

    fn pickable_ids(&self) -> Vec<RowId> {
        self.rows().iter().filter_map(Row::id).collect()
    }

    /// The row picked, if the page has a run or an ask.
    pub(crate) fn picked(&self) -> Option<Row<'_>> {
        self.rows().into_iter().filter(Row::pickable).nth(self.pick)
    }

    /// Each row with whether it is the picked one.
    pub(crate) fn marked_rows(&self) -> Vec<(Row<'_>, bool)> {
        let mut seen = 0;
        self.rows()
            .into_iter()
            .map(|row| {
                let picked = row.pickable() && seen == self.pick;
                seen += usize::from(row.pickable());
                (row, picked)
            })
            .collect()
    }

    /// Picks the row at this index of [`PatchPage::rows`]: `Some(true)` when
    /// it was picked already, `None` when it can't be picked.
    pub(crate) fn pick_row(&mut self, row: usize) -> Option<bool> {
        let rows = self.rows();
        if !rows.get(row)?.pickable() {
            return None;
        }
        let pick = rows[..row].iter().filter(|row| row.pickable()).count();
        let again = pick == self.pick;
        self.pick = pick;
        self.picked_by_hand = true;
        self.picked_id = self.pickable_ids().get(pick).cloned();
        self.follow();
        Some(again)
    }

    pub(crate) fn step(&mut self, down: bool) {
        let ids = self.pickable_ids();
        self.pick = if down {
            (self.pick + 1).min(ids.len().saturating_sub(1))
        } else {
            self.pick.saturating_sub(1)
        };
        self.picked_by_hand = true;
        self.picked_id = ids.get(self.pick).cloned();
        self.follow();
    }

    /// The run the pick is on, or the run that raised the ask picked.
    pub(crate) fn picked_run(&self) -> Option<&RunView> {
        let key = match self.picked()? {
            Row::Run(run) => return Some(run),
            Row::Ask(ask) => ask.run.clone()?,
            Row::Step(_) => return None,
        };
        self.view
            .as_ref()?
            .steps
            .iter()
            .flat_map(|step| &step.runs)
            .find(|run| run.key == key)
    }

    /// Shows the newest line again.
    fn follow(&mut self) {
        self.following = true;
        self.offset = 0;
    }

    /// How far back the window can go with `lines` to show.
    fn top(&self, lines: usize) -> usize {
        lines.saturating_sub(self.output_height.get().max(1))
    }

    /// Keeps a scrolled-back window on the same lines while `grown` lines
    /// arrive below it, as far as the top of `lines` allows.
    pub(crate) fn hold(&mut self, grown: usize, lines: usize) {
        if !self.following {
            self.offset = (self.offset + grown).min(self.top(lines));
        }
    }

    /// Scrolls the output one line back, to at most `lines` kept.
    pub(crate) fn scroll_back(&mut self, lines: usize) {
        if self.offset < self.top(lines) {
            self.offset += 1;
            self.following = false;
        }
    }

    /// Scrolls one line toward the newest; reaching it follows again.
    pub(crate) fn scroll_forward(&mut self) {
        self.offset = self.offset.saturating_sub(1);
        self.following = self.offset == 0;
    }

    /// Jumps to the newest line and follows.
    pub(crate) fn scroll_to_end(&mut self) {
        self.follow();
    }

    /// The workdir path to copy: the view's, else the list's.
    pub(crate) fn workdir(&self, patches: &[PatchSummary]) -> Option<String> {
        match &self.view {
            Some(view) => Some(view.summary.workdir.clone()),
            None => patches
                .iter()
                .find(|summary| summary.id == self.patch)
                .map(|summary| summary.workdir.clone()),
        }
    }
}
