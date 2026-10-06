//! The workflow model: a `.patchbay/workflows/<id>.toml` file read into steps,
//! edges and layout, written back, and fingerprinted (D10, D22).

mod error;
mod file;
mod fingerprint;
mod step;

use std::collections::BTreeMap;

use schemars::JsonSchema;
use schemars::Schema;
use schemars::generate::SchemaSettings;
use schemars::transform::RecursiveTransform;
use serde::{Deserialize, Serialize};

use crate::{Outcome, StepId, WorkflowId};

use file::WorkflowFile;

pub use error::WorkflowError;
pub use fingerprint::WorkflowFingerprint;
pub use step::{
    AgentStep, Devices, Effort, FanoutMode, FanoutStep, HandoffSpec, LaneSpec, LanesFrom, MergeBy,
    MergeStep, OnConflict, OnLaneFail, Permissions, PickStep, Picker, ReviewStep, RouteStep,
    ShellStep, Step, Verdict,
};

/// A workflow: steps joined by edges, read from `.patchbay/workflows/<id>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workflow {
    /// The file stem; never written into the file.
    pub id: WorkflowId,
    /// Display label.
    pub name: String,
    /// The step a patch starts at.
    pub start: StepId,
    /// The `[[step]]` entries, in file order.
    pub steps: Vec<Step>,
    /// The `[[edge]]` entries, in file order; an edge's position is its `EdgeId`.
    pub edges: Vec<Edge>,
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
    /// How many times a loop edge may be taken in one patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_cap: Option<u32>,
    /// Text drawn on the edge in the editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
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
            steps: file.steps,
            edges: file.edges,
            layout: file.layout,
        })
    }

    /// Writes the workflow as TOML (`[[step]]`, `[[edge]]`, `[layout]`); the id is not written.
    pub fn to_toml(&self) -> Result<String, WorkflowError> {
        let file = WorkflowFile {
            name: self.name.clone(),
            start: self.start.clone(),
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
    SchemaSettings::draft2020_12()
        .with_transform(RecursiveTransform(drop_null))
        .into_generator()
        .into_root_schema_for::<WorkflowFile>()
        .to_value()
}

/// Removes the `null` schemars allows for an `Option` field: TOML has no
/// null, an optional key is one you leave out.
fn drop_null(schema: &mut Schema) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    if let Some(serde_json::Value::Array(types)) = object.get_mut("type") {
        types.retain(|kind| kind != "null");
        if let [only] = types.as_slice() {
            let only = only.clone();
            object.insert("type".to_string(), only);
        }
    }
    if let Some(serde_json::Value::Array(options)) = object.get_mut("anyOf") {
        options.retain(|option| option.get("type").is_none_or(|kind| kind != "null"));
        if let [serde_json::Value::Object(only)] = options.as_slice() {
            let only = only.clone();
            object.remove("anyOf");
            object.extend(only);
        }
    }
}
