//! The TOML file shape of a workflow, and reading it with each error's TOML path.

use schemars::generate::SchemaSettings;
use schemars::transform::RecursiveTransform;
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{Edge, Layout, Step, WorkflowError};
use crate::{StepId, StepKind};

/// A workflow file, `.patchbay/workflows/<id>.toml`: steps joined by edges.
/// Its file stem is the workflow's id.
// What `to_toml` writes and the JSON Schema describes.
#[derive(Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Workflow")]
pub(super) struct WorkflowFile {
    /// Display label.
    pub name: String,
    /// The step a patch starts at.
    pub start: StepId,
    /// The steps; `kind` picks the settings each one takes.
    #[serde(default, rename = "step", skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
    /// Links between steps; an edge routes on the outcome of the step it leaves.
    #[serde(default, rename = "edge", skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<Edge>,
    /// Canvas positions, `step = [x, y]`; editor only, not part of the fingerprint.
    #[serde(default, skip_serializing_if = "Layout::is_empty")]
    pub layout: Layout,
}

/// A workflow file with its steps still raw tables.
///
/// Steps are read in a second pass, kind first, because serde's tagged enums
/// buffer their content and lose both unknown keys' paths and
/// `deny_unknown_fields`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowFile {
    name: String,
    start: StepId,
    #[serde(default)]
    step: Vec<toml::Table>,
    #[serde(default)]
    edge: Vec<Edge>,
    #[serde(default)]
    layout: Layout,
}

impl WorkflowFile {
    /// Reads a workflow file's text.
    pub fn read(text: &str) -> Result<Self, WorkflowError> {
        let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
            // The full report: it carries the line and column.
            WorkflowError::Syntax {
                message: error.to_string().trim_end().to_string(),
            }
        })?;
        let raw: RawWorkflowFile = deserialize_at("", toml::Value::Table(table))?;
        let steps = raw
            .step
            .into_iter()
            .enumerate()
            .map(|(index, table)| read_step(index, table))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            name: raw.name,
            start: raw.start,
            steps,
            edges: raw.edge,
            layout: raw.layout,
        })
    }

    /// The file's JSON Schema.
    pub fn schema() -> serde_json::Value {
        SchemaSettings::draft2020_12()
            .with_transform(RecursiveTransform(drop_null))
            .into_generator()
            .into_root_schema_for::<Self>()
            .to_value()
    }
}

/// Reads one `[[step]]` table: its `kind`, then that kind's settings.
fn read_step(index: usize, mut table: toml::Table) -> Result<Step, WorkflowError> {
    let at = format!("step[{index}]");
    let Some(kind) = table.remove("kind") else {
        return Err(WorkflowError::Shape {
            path: at,
            message: "missing field `kind`".to_string(),
        });
    };
    let kind: StepKind = deserialize_at(&format!("{at}.kind"), kind)?;
    let settings = toml::Value::Table(table);
    let step = match kind {
        StepKind::Agent => Step::Agent(deserialize_at(&at, settings)?),
        StepKind::Shell => Step::Shell(deserialize_at(&at, settings)?),
        StepKind::Review => Step::Review(deserialize_at(&at, settings)?),
        StepKind::Route => Step::Route(deserialize_at(&at, settings)?),
        StepKind::Fanout => Step::Fanout(deserialize_at(&at, settings)?),
        StepKind::Pick => Step::Pick(deserialize_at(&at, settings)?),
        StepKind::Merge => Step::Merge(deserialize_at(&at, settings)?),
    };
    Ok(step)
}

/// Deserializes `value`, which sits at TOML path `at` in the file; a failure
/// reports the full path to the bad key.
fn deserialize_at<T: DeserializeOwned>(at: &str, value: toml::Value) -> Result<T, WorkflowError> {
    serde_path_to_error::deserialize(value).map_err(|error| WorkflowError::Shape {
        path: join_path(at, &error.path().to_string()),
        message: error.inner().message().to_string(),
    })
}

/// Joins a path prefix and a `serde_path_to_error` path (`.` when empty).
fn join_path(at: &str, rest: &str) -> String {
    if rest == "." {
        at.to_string()
    } else if at.is_empty() || rest.starts_with('[') {
        format!("{at}{rest}")
    } else {
        format!("{at}.{rest}")
    }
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
