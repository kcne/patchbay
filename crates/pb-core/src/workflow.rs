//! The workflow model: a `.patchbay/workflows/<id>.toml` file read into steps,
//! edges and layout, written back, and fingerprinted (D10, D22).

mod error;
mod file;
mod fingerprint;
mod json;
mod step;
mod validate;

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Outcome, StepId, WorkflowId};

use file::WorkflowFile;

pub use error::WorkflowError;
pub use fingerprint::WorkflowFingerprint;
pub use step::{
    AgentStep, Devices, Effort, FanoutMode, FanoutStep, HandoffSpec, Join, LaneSpec, LanesFrom,
    MergeBy, OnConflict, OnLaneFail, PermissionRule, Permissions, Picker, Review, ReviewScope,
    Reviewer, RouteStep, ShellStep, Step, Verdict,
};
pub use validate::{Diagnostic, DiagnosticId, Severity, ValidWorkflow};

/// A workflow: steps joined by edges, read from `.patchbay/workflows/<id>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workflow {
    /// The file stem; never written into the file.
    pub id: WorkflowId,
    /// Display label.
    pub name: String,
    /// The step a patch starts at.
    pub start: StepId,
    /// How many runs each step may have, unless it sets its own; 3 when absent.
    pub max_runs: Option<NonZeroU32>,
    /// How many sweeps of this workflow a patch may have before only a
    /// person follows up into it; 1 when absent (D43).
    pub max_sweeps: Option<NonZeroU32>,
    /// The `[[step]]` entries, in file order.
    pub steps: Vec<Step>,
    /// The `[[edge]]` entries, in file order; an edge's position is its `EdgeId`.
    pub edges: Vec<Edge>,
    /// `[workdir]`: how each workdir is prepared and cleaned up (D42).
    pub workdir: Option<WorkdirEnv>,
    /// Canvas positions; editor only.
    pub layout: Layout,
}

/// A link from one step to the next, taken when `from` ends with the edge's outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    /// The step the edge leaves.
    pub from: StepId,
    /// The step the edge enters.
    pub to: StepId,
    /// The outcome it routes on, as written; when absent, the default outcome
    /// of the step it leaves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<Outcome>,
    /// Text drawn on the edge in the editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whether the next run starts fresh or forks the step's latest session (D37).
    #[serde(default, skip_serializing_if = "EdgeSession::is_fresh")]
    pub session: EdgeSession,
}

/// `session` on an edge: how the run it spawns starts (D37).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EdgeSession {
    /// A new session.
    #[default]
    Fresh,
    /// A fork of the session of the entered step's latest run.
    Continue,
}

impl EdgeSession {
    /// True for the default, which a written edge leaves out.
    pub fn is_fresh(&self) -> bool {
        *self == Self::Fresh
    }
}

/// `[workdir]`: commands run when a workdir is made and removed (D42).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkdirEnv {
    /// Run in a new workdir before the first step (copy `.env`, install dependencies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    /// Run in a workdir before it is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teardown: Option<String>,
}

impl WorkdirEnv {
    /// True when it names no command: the same as no `[workdir]` at all.
    pub(crate) fn is_empty(&self) -> bool {
        self.setup.is_none() && self.teardown.is_none()
    }
}

/// Canvas positions of steps; editor only, not part of the fingerprint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Layout(pub BTreeMap<StepId, [i32; 2]>);

impl Layout {
    /// True when no step has a position.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Workflow {
    /// Parses a workflow file; `id` is its file stem. Unknown keys fail with their TOML path.
    pub fn from_toml(id: WorkflowId, text: &str) -> Result<Self, WorkflowError> {
        let file = WorkflowFile::read(text)?;
        Ok(Self {
            id,
            name: file.name,
            start: file.start,
            max_runs: file.max_runs,
            max_sweeps: file.max_sweeps,
            steps: file.steps,
            edges: file.edges,
            workdir: file.workdir,
            layout: file.layout,
        })
    }

    /// Writes the workflow as TOML (`[[step]]`, `[[edge]]`, `[layout]`); the id is not written.
    pub fn to_toml(&self) -> Result<String, WorkflowError> {
        let file = WorkflowFile {
            name: self.name.clone(),
            start: self.start.clone(),
            max_runs: self.max_runs,
            max_sweeps: self.max_sweeps,
            workdir: self.workdir.clone(),
            steps: self.steps.clone(),
            edges: self.edges.clone(),
            layout: self.layout.clone(),
        };
        toml::to_string(&file).map_err(|error| WorkflowError::Write {
            message: error.to_string(),
        })
    }

    /// sha256 of the normalized model without layout or id (D10).
    pub fn fingerprint(&self) -> WorkflowFingerprint {
        WorkflowFingerprint::of(self)
    }

    /// The outcome an edge routes on: its `on`, or its source step kind's default.
    pub fn edge_outcome(&self, edge: &Edge) -> Option<Outcome> {
        edge.on.clone().or_else(|| {
            self.step(&edge.from)
                .and_then(|step| step.kind().default_outcome())
        })
    }

    /// The step with this id, if the workflow has one.
    pub fn step(&self, id: &StepId) -> Option<&Step> {
        self.steps.iter().find(|step| step.id() == id)
    }
}

/// JSON Schema of a workflow file (for `cargo xtask schema` and the snapshot test).
pub fn workflow_schema() -> serde_json::Value {
    WorkflowFile::schema()
}
