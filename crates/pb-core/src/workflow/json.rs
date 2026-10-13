//! A workflow as JSON, the form a `SweepStarted` event stores it in: the
//! whole model, id and layout included, so the pinned workflow reads back as
//! the patch saw it.

use std::num::NonZeroU32;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::file::{StepTable, join_path, read_step, table};
use super::{Edge, Layout, Step, WorkdirEnv, Workflow, WorkflowError};
use crate::{StepId, WorkflowId};

/// What `Workflow::to_json` writes.
#[derive(Serialize)]
struct WorkflowJson<'a> {
    id: &'a WorkflowId,
    name: &'a str,
    start: &'a StepId,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_runs: Option<NonZeroU32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_sweeps: Option<NonZeroU32>,
    steps: &'a [Step],
    edges: &'a [Edge],
    #[serde(skip_serializing_if = "Option::is_none")]
    workdir: Option<&'a WorkdirEnv>,
    layout: &'a Layout,
}

/// A stored workflow with its steps still raw objects, read kind first like
/// a workflow file's.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowJson {
    id: WorkflowId,
    name: String,
    start: StepId,
    #[serde(default)]
    max_runs: Option<NonZeroU32>,
    #[serde(default)]
    max_sweeps: Option<NonZeroU32>,
    steps: Vec<Map<String, Value>>,
    edges: Vec<Edge>,
    #[serde(default, deserialize_with = "table")]
    workdir: Option<WorkdirEnv>,
    layout: Layout,
}

impl StepTable for Map<String, Value> {
    type Value = Value;

    fn take_kind(&mut self) -> Option<Value> {
        self.remove("kind")
    }

    fn has_permissions_device(&self) -> bool {
        self.get("devices")
            .and_then(Value::as_object)
            .is_some_and(|devices| devices.contains_key("permissions"))
    }

    fn into_value(self) -> Value {
        Value::Object(self)
    }

    fn deserialize_at<T: DeserializeOwned>(at: &str, value: Value) -> Result<T, WorkflowError> {
        deserialize_at(at, value)
    }
}

impl Workflow {
    /// The workflow as one JSON object: `id`, `name`, `start`, `max_runs`
    /// and `max_sweeps` (when set), `steps`, `edges`, `workdir` (when set), `layout`.
    pub(crate) fn to_json(&self) -> Value {
        let json = WorkflowJson {
            id: &self.id,
            name: &self.name,
            start: &self.start,
            max_runs: self.max_runs,
            max_sweeps: self.max_sweeps,
            steps: &self.steps,
            edges: &self.edges,
            workdir: self.workdir.as_ref(),
            layout: &self.layout,
        };
        // Steps, edges and layout serialize to strings, numbers and
        // string-keyed objects, so this never fails; pb-core doesn't panic.
        serde_json::to_value(&json).unwrap_or(Value::Null)
    }

    /// Reads what `to_json` wrote; a failure names the JSON path of the bad key.
    pub(crate) fn from_json(value: Value) -> Result<Self, WorkflowError> {
        // Serde would read an array positionally and name the private
        // struct for anything else; say what a workflow is instead.
        if !value.is_object() {
            return Err(WorkflowError::Shape {
                path: String::new(),
                message: "a workflow is a JSON object".to_string(),
            });
        }
        let raw: RawWorkflowJson = deserialize_at("", value)?;
        let steps = raw
            .steps
            .into_iter()
            .enumerate()
            .map(|(index, table)| read_step(&format!("steps[{index}]"), table))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            id: raw.id,
            name: raw.name,
            start: raw.start,
            max_runs: raw.max_runs,
            max_sweeps: raw.max_sweeps,
            steps,
            edges: raw.edges,
            workdir: raw.workdir,
            layout: raw.layout,
        })
    }
}

/// Deserializes `value`, which sits at JSON path `at`; a failure reports the
/// full path to the bad key.
fn deserialize_at<T: DeserializeOwned>(at: &str, value: Value) -> Result<T, WorkflowError> {
    serde_path_to_error::deserialize(value).map_err(|error| WorkflowError::Shape {
        path: join_path(at, &error.path().to_string()),
        message: error.inner().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEATURE: &str = include_str!("../../tests/fixtures/feature.toml");
    const EVERY_FIELD: &str = include_str!("../../tests/fixtures/every_field.toml");

    fn parse(text: &str) -> Workflow {
        Workflow::from_toml(WorkflowId::new("feature").unwrap(), text).unwrap()
    }

    #[test]
    fn workflow_roundtrips_through_json() {
        for text in [FEATURE, EVERY_FIELD] {
            let workflow = parse(text);

            let read_back = Workflow::from_json(workflow.to_json()).unwrap();

            assert_eq!(read_back, workflow);
        }
    }

    #[test]
    fn unknown_step_key_names_its_json_path() {
        let mut json = parse(FEATURE).to_json();
        json["steps"][1]["modle"] = Value::from("opus");

        let error = Workflow::from_json(json).unwrap_err();

        match error {
            WorkflowError::Shape { path, .. } => assert_eq!(path, "steps[1].modle"),
            other => panic!("expected a shape error, got {other:?}"),
        }
    }
}
