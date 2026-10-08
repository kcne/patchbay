//! A workflow as JSON, the form a `SweepStarted` event stores it in: the
//! whole model, id and layout included, so the pinned workflow reads back as
//! the patch saw it.

use serde_json::Value;

use super::{Workflow, WorkflowError};

impl Workflow {
    /// The workflow as one JSON object.
    pub(crate) fn to_json(&self) -> Value {
        todo!()
    }

    /// Reads what `to_json` wrote; a failure names the JSON path of the bad key.
    pub(crate) fn from_json(value: Value) -> Result<Self, WorkflowError> {
        todo!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkflowId;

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
