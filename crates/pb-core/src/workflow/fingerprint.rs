//! The workflow fingerprint: which form of a workflow a patch ran (D10).

use std::fmt;
use std::fmt::Write;
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{ConductorSpec, Edge, Step, Workflow};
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
        let digest = Sha256::digest(sorted_keys(canonical(workflow)).to_string());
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

/// What the fingerprint hashes: serde's shape for the steps and edges, so a
/// new field counts without anyone listing it here.
#[derive(Debug, Serialize)]
struct Canonical<'a> {
    name: &'a str,
    start: &'a StepId,
    // Absent stays absent, so a workflow written before `max_runs` keeps its
    // fingerprint.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_runs: Option<NonZeroU32>,
    // Absent stays absent, for workflows written before `max_phases`.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_phases: Option<NonZeroU32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conductor: Option<&'a ConductorSpec>,
    steps: Vec<Step>,
    edges: Vec<Edge>,
}

/// The JSON the fingerprint hashes: the model without layout or id, every
/// edge's `on` filled in, and an empty `permissions` dropped,
/// since writing one out changes nothing the workflow does.
fn canonical(workflow: &Workflow) -> Value {
    // Exhaustive, so a new workflow field doesn't compile until someone
    // decides whether it changes what the workflow does.
    let Workflow {
        id: _,
        name,
        start,
        max_runs,
        max_phases,
        conductor,
        steps,
        edges,
        layout: _,
    } = workflow;
    let edges = edges
        .iter()
        .map(|edge| Edge {
            on: workflow.edge_outcome(edge),
            ..edge.clone()
        })
        .collect();
    let steps = steps.iter().map(Step::without_empty_permissions).collect();
    let canonical = Canonical {
        name,
        start,
        max_runs: *max_runs,
        max_phases: *max_phases,
        // An empty table says what no table says.
        conductor: conductor
            .as_ref()
            .filter(|table| **table != ConductorSpec::default()),
        steps,
        edges,
    };
    // serde_json fails only on a map with non-string keys or a custom
    // `Serialize` that errors; steps and edges hold strings, numbers and
    // string-keyed structs, so this never fails. pb-core doesn't panic, so
    // the fallback still tells workflows apart: their `Debug` form.
    serde_json::to_value(&canonical).unwrap_or_else(|_| Value::String(format!("{canonical:?}")))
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
