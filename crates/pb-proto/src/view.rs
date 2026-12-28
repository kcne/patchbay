//! Snapshots the daemon folds from a patch's events; events never cross the wire (D25).

use std::collections::BTreeMap;

use jiff::Timestamp;
use pb_core::{
    AskId, AskKind, EdgeId, Outcome, PatchId, PatchStatus, ReviewScope, RunKey, StepId, StepKind,
    TerminalId, TerminalKind,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where a run is in its life.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Wants a terminal.
    Pending,
    /// Its terminal is running.
    Live,
    /// Its terminal ended with no outcome.
    Exited,
    /// It ended with an outcome.
    Done,
}

/// One row of the Patches view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchSummary {
    pub id: PatchId,
    pub name: String,
    pub brief: String,
    /// The repo's path, on the daemon's disk.
    pub repo: String,
    /// Where the workdir is, on the daemon's disk.
    pub workdir: String,
    pub branch: String,
    /// The patch title (D53), once someone gave one; until then a client
    /// shows the brief's first line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The step the patch is in.
    pub step: Option<StepId>,
    pub run_state: Option<RunState>,
    pub open_asks: u32,
    pub status: PatchStatus,
    /// When the patch's status last changed (RFC 3339). The Unix epoch
    /// when `stuck` is set: the daemon can't read the patch, so the time is
    /// unknown and a client should not show an age.
    pub status_since: Timestamp,
    /// Set while the daemon can't carry the patch on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stuck: Option<Stuck>,
    /// The URL of the repo's `origin` remote, without any credentials in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    /// The pull request of the patch's branch, as `gh` last reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PullRequest>,
}

/// A patch's pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PullRequest {
    pub number: u64,
    pub url: String,
    pub state: PrState,
}

/// Where a pull request is in its life.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Open,
    /// Open, and marked as a draft.
    Draft,
    Merged,
    /// Closed without a merge.
    Closed,
}

/// Why a patch's carry loop ended; it stays listed until `patch.resume` retries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Stuck {
    pub error: String,
}

/// A patch with its steps, runs and asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchView {
    pub summary: PatchSummary,
    pub steps: Vec<StepView>,
    /// The edges the current phase took, in order, with their ends.
    pub edges_taken: Vec<TakenEdge>,
    /// The current phase's workflow as a graph; none for a session phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<GraphView>,
    pub asks: Vec<AskView>,
    /// The patch's own terminals (D54), oldest first, closed ones too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminals: Vec<PatchTerminalView>,
}

/// A terminal of the patch's own: a shell tab or the Conductor's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchTerminalView {
    pub terminal: TerminalId,
    pub kind: TerminalKind,
    pub opened: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Timestamp>,
}

/// The current phase's workflow as a graph: every edge, and the file's `[layout]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GraphView {
    pub edges: Vec<EdgeView>,
    /// Step positions the workflow file sets; empty when the client lays out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub layout: BTreeMap<StepId, [i32; 2]>,
}

impl GraphView {
    /// The edge with this id.
    pub fn edge(&self, id: EdgeId) -> Option<&EdgeView> {
        self.edges.iter().find(|edge| edge.id == id)
    }
}

/// One edge of the workflow, taken or not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EdgeView {
    pub id: EdgeId,
    pub from: StepId,
    pub to: StepId,
    /// The outcome port it leaves from; none for the step's default outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// An edge the current phase took, with its ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TakenEdge {
    pub id: EdgeId,
    pub from: StepId,
    pub to: StepId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// A step with the runs it has had.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StepView {
    pub id: StepId,
    pub kind: StepKind,
    /// The step's run cap in this phase (D22; default 3).
    pub max_runs: u32,
    pub runs: Vec<RunView>,
}

/// One run of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunView {
    pub key: RunKey,
    pub state: RunState,
    pub outcome: Option<Outcome>,
    pub runs_used: u32,
    pub terminal: Option<TerminalId>,
    /// Whether the run wrote a handoff.
    pub handoff: bool,
    /// When its first terminal started; absent until then. A run waiting
    /// after a Continue is pending yet keeps this start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<Timestamp>,
    /// When it was done or its terminal exited; absent while it is live or
    /// waiting after a Continue. A run a phase close ended before it started
    /// has an end and no start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Timestamp>,
}

/// An open ask in the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskView {
    pub id: AskId,
    pub patch: PatchId,
    pub kind: AskKind,
    /// For a `next` ask, why it opened (`failed(workdir)`, `reopened`…).
    pub why: Option<String>,
    pub run: Option<RunKey>,
    pub text: Option<String>,
    /// The steps a `next` ask can go to.
    pub steps: Vec<StepId>,
    /// The agent's choices for a `question` ask.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// For a `review` ask, what it reviews: the run's diff or the phase's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ReviewScope>,
    /// For a `review` ask, how many times its run has stopped for review
    /// (D46): a later stop refreshes the same ask and bumps this, so the
    /// app sees the diff and handoffs moved.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub revision: u32,
    /// When the ask opened.
    pub opened: Timestamp,
}

impl AskView {
    /// Whether this is a review ask over its whole phase's diff.
    pub fn is_phase_review(&self) -> bool {
        self.scope == Some(ReviewScope::Phase)
    }
}

fn is_zero(revision: &u32) -> bool {
    *revision == 0
}
