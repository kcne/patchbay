//! The workflow fingerprint: which form of a workflow a patch ran (D10).

use std::fmt;
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::{
    Devices, Edge, Effort, FanoutMode, HandoffSpec, LaneSpec, LanesFrom, MergeBy, OnConflict,
    OnLaneFail, Permissions, Picker, Step, Verdict, Workflow,
};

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

/// The JSON the fingerprint hashes, built by hand so it can't fail: the
/// shape serde writes for the model (`kind` tag, absent options left out),
/// without layout or id, and every edge's `on` filled in.
fn canonical(workflow: &Workflow) -> Value {
    let mut object = Map::new();
    put(&mut object, "name", text(&workflow.name));
    put(&mut object, "start", text(&workflow.start));
    let steps = workflow.steps.iter().map(step).collect();
    put(&mut object, "steps", Value::Array(steps));
    let edges = workflow
        .edges
        .iter()
        .map(|one| {
            edge(&Edge {
                on: workflow.edge_outcome(one),
                ..one.clone()
            })
        })
        .collect();
    put(&mut object, "edges", Value::Array(edges));
    Value::Object(object)
}

fn step(step: &Step) -> Value {
    let mut object = Map::new();
    put(&mut object, "kind", text(step.kind()));
    put(&mut object, "id", text(step.id()));
    maybe(&mut object, "label", step.label().map(text));
    match step {
        Step::Agent(agent) => {
            put(&mut object, "harness", text(&agent.harness));
            maybe(&mut object, "model", agent.model.as_ref().map(text));
            maybe(&mut object, "effort", agent.effort.map(effort));
            maybe(&mut object, "prompt", agent.prompt.as_ref().map(text));
            maybe(&mut object, "handoff", agent.handoff.as_ref().map(handoff));
            maybe(&mut object, "devices", agent.devices.as_ref().map(devices));
        }
        Step::Shell(shell) => put(&mut object, "command", text(&shell.command)),
        Step::Review(review) => maybe(&mut object, "prompt", review.prompt.as_ref().map(text)),
        Step::Route(route) => {
            put(&mut object, "harness", text(&route.harness));
            maybe(&mut object, "model", route.model.as_ref().map(text));
            maybe(&mut object, "effort", route.effort.map(effort));
            maybe(&mut object, "prompt", route.prompt.as_ref().map(text));
        }
        Step::Fanout(fanout) => {
            put(&mut object, "mode", text(fanout_mode(fanout.mode)));
            if !fanout.lanes.is_empty() {
                let lanes = fanout.lanes.iter().map(lane).collect();
                put(&mut object, "lanes", Value::Array(lanes));
            }
            maybe(
                &mut object,
                "lanes_from",
                fanout.lanes_from.as_ref().map(lanes_from),
            );
            maybe(&mut object, "count", fanout.count.map(Value::from));
            maybe(
                &mut object,
                "on_lane_fail",
                fanout.on_lane_fail.map(on_lane_fail),
            );
        }
        Step::Pick(pick) => {
            put(&mut object, "of", text(&pick.of));
            put(&mut object, "picker", text(picker(pick.picker)));
            maybe(&mut object, "judge", pick.judge.as_ref().map(lane));
            maybe(&mut object, "criteria", pick.criteria.as_ref().map(text));
        }
        Step::Merge(merge) => {
            maybe(&mut object, "of", merge.of.as_ref().map(text));
            put(&mut object, "merge", text(merge_by(merge.merge)));
            maybe(
                &mut object,
                "on_conflict",
                merge.on_conflict.map(on_conflict),
            );
        }
    }
    Value::Object(object)
}

fn edge(edge: &Edge) -> Value {
    let mut object = Map::new();
    put(&mut object, "from", text(&edge.from));
    put(&mut object, "to", text(&edge.to));
    maybe(&mut object, "on", edge.on.as_ref().map(text));
    maybe(&mut object, "loop_cap", edge.loop_cap.map(Value::from));
    maybe(&mut object, "label", edge.label.as_ref().map(text));
    Value::Object(object)
}

fn lane(lane: &LaneSpec) -> Value {
    let mut object = Map::new();
    put(&mut object, "harness", text(&lane.harness));
    maybe(&mut object, "model", lane.model.as_ref().map(text));
    Value::Object(object)
}

fn lanes_from(from: &LanesFrom) -> Value {
    let mut object = Map::new();
    put(&mut object, "step", text(&from.step));
    put(&mut object, "section", text(&from.section));
    Value::Object(object)
}

fn handoff(handoff: &HandoffSpec) -> Value {
    let required = handoff.required.iter().map(text).collect();
    let mut object = Map::new();
    put(&mut object, "required", Value::Array(required));
    Value::Object(object)
}

fn devices(devices: &Devices) -> Value {
    let mut object = Map::new();
    maybe(
        &mut object,
        "permissions",
        devices.permissions.as_ref().map(permissions),
    );
    Value::Object(object)
}

fn permissions(permissions: &Permissions) -> Value {
    let mut object = Map::new();
    maybe(&mut object, "write", permissions.write.map(verdict));
    maybe(&mut object, "shell", permissions.shell.map(verdict));
    maybe(&mut object, "network", permissions.network.map(verdict));
    maybe(&mut object, "git_push", permissions.git_push.map(verdict));
    Value::Object(object)
}

fn effort(effort: Effort) -> Value {
    text(match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
    })
}

fn verdict(verdict: Verdict) -> Value {
    text(match verdict {
        Verdict::Allow => "allow",
        Verdict::Ask => "ask",
        Verdict::Deny => "deny",
    })
}

fn fanout_mode(mode: FanoutMode) -> &'static str {
    match mode {
        FanoutMode::Takes => "takes",
        FanoutMode::Parts => "parts",
    }
}

fn on_lane_fail(on: OnLaneFail) -> Value {
    text(match on {
        OnLaneFail::Continue => "continue",
        OnLaneFail::RetryOnce => "retry_once",
    })
}

fn picker(picker: Picker) -> &'static str {
    match picker {
        Picker::Human => "human",
        Picker::Judge => "judge",
    }
}

fn merge_by(merge: MergeBy) -> &'static str {
    match merge {
        MergeBy::Git => "git",
        MergeBy::Handoffs => "handoffs",
    }
}

fn on_conflict(on: OnConflict) -> Value {
    text(match on {
        OnConflict::Ask => "ask",
        OnConflict::Agent => "agent",
    })
}

fn text(value: impl ToString) -> Value {
    Value::String(value.to_string())
}

fn put(object: &mut Map<String, Value>, key: &str, value: Value) {
    object.insert(key.to_string(), value);
}

/// Puts `value` when there is one; serde's `skip_serializing_if = "Option::is_none"`.
fn maybe(object: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        put(object, key, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkflowId;

    /// Every step kind with every optional field set.
    const EVERY_FIELD: &str = r#"
name = "Every field"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
label = "Plan"
harness = "acp:gemini"
model = "opus"
effort = "medium"
prompt = "p"
handoff.required = ["A"]
devices.permissions = { write = "allow", shell = "ask", network = "deny", git_push = "deny" }

[[step]]
id = "bare"
kind = "agent"
harness = "codex"
devices = {}

[[step]]
id = "tc"
kind = "shell"
label = "T"
command = "true"

[[step]]
id = "review"
kind = "review"
label = "R"
prompt = "look"

[[step]]
id = "route"
kind = "route"
label = "Ro"
harness = "claude-code"
model = "m"
effort = "low"
prompt = "pick"

[[step]]
id = "takes"
kind = "fanout"
label = "F"
mode = "takes"
lanes = [{ harness = "codex", model = "x" }, { harness = "codex" }]
count = 2
on_lane_fail = "retry_once"

[[step]]
id = "parts"
kind = "fanout"
mode = "parts"
lanes_from = { step = "plan", section = "S" }
on_lane_fail = "continue"

[[step]]
id = "pick"
kind = "pick"
label = "P"
of = "takes"
picker = "judge"
judge = { harness = "codex", model = "j" }
criteria = "c"

[[step]]
id = "pick2"
kind = "pick"
of = "takes"
picker = "human"

[[step]]
id = "merge"
kind = "merge"
label = "M"
of = "parts"
merge = "handoffs"
on_conflict = "agent"

[[step]]
id = "merge2"
kind = "merge"
merge = "git"
on_conflict = "ask"

[[edge]]
from = "plan"
to = "tc"
label = "go"

[[edge]]
from = "review"
to = "plan"
on = "changes"
loop_cap = 2

[[edge]]
from = "route"
to = "tc"
on = "small"
"#;

    #[test]
    fn canonical_json_matches_serde() {
        let workflow = match WorkflowId::new("every") {
            Ok(id) => Workflow::from_toml(id, EVERY_FIELD),
            Err(error) => panic!("{error}"),
        };
        let workflow = workflow.unwrap_or_else(|error| panic!("{error}"));
        let edges: Vec<Edge> = workflow
            .edges
            .iter()
            .map(|edge| Edge {
                on: workflow.edge_outcome(edge),
                ..edge.clone()
            })
            .collect();
        let by_serde = serde_json::json!({
            "name": workflow.name,
            "start": workflow.start,
            "steps": workflow.steps,
            "edges": edges,
        });

        let by_hand = canonical(&workflow);

        assert_eq!(sorted_keys(by_hand), sorted_keys(by_serde));
    }
}
