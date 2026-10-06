//! The workflow fingerprint: which form of a workflow a patch ran (D10).

use std::fmt;
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Edge, Step, Workflow};
use crate::StepId;

/// Lowercase hex sha256 of a workflow's normalized model.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkflowFingerprint(String);

impl WorkflowFingerprint {
    /// The fingerprint as 64 lowercase hex digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Hashes the parts of `workflow` that change what it does: not its id
    /// or layout, and every edge's `on` filled in, so writing a default
    /// outcome out doesn't change the fingerprint.
    pub(super) fn of(workflow: &Workflow) -> Self {
        let normalized = Normalized {
            name: &workflow.name,
            start: &workflow.start,
            steps: &workflow.steps,
            edges: workflow
                .edges
                .iter()
                .map(|edge| Edge {
                    on: workflow.edge_outcome(edge),
                    ..edge.clone()
                })
                .collect(),
        };
        let value = match serde_json::to_value(&normalized) {
            Ok(value) => value,
            // Only maps with non-string keys fail, and the model has none.
            Err(error) => unreachable!("a workflow always converts to JSON: {error}"),
        };
        let digest = Sha256::digest(sorted_keys(value).to_string());
        let mut hex = String::with_capacity(64);
        for byte in digest {
            // Writing to a String never fails.
            let _ = write!(hex, "{byte:02x}");
        }
        Self(hex)
    }
}

impl fmt::Display for WorkflowFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the fingerprint hashes.
#[derive(Serialize)]
struct Normalized<'a> {
    name: &'a str,
    start: &'a StepId,
    steps: &'a [Step],
    edges: Vec<Edge>,
}

/// `value` with every object's keys in sorted order, so the hash doesn't hang
/// on field order or on serde_json's `preserve_order` feature.
fn sorted_keys(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, sorted_keys(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted_keys).collect()),
        other => other,
    }
}
