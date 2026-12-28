//! The TOML file shape of a workflow, and reading it with each error's TOML path.

use std::num::NonZeroU32;

use schemars::generate::SchemaSettings;
use schemars::transform::RecursiveTransform;
use schemars::{JsonSchema, Schema};
use std::fmt;
use std::marker::PhantomData;

use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::{ConductorSpec, Edge, Layout, Step, WorkflowError};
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
    /// How many runs each step may have in one phase, unless it sets its own; 3 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<NonZeroU32>,
    /// How many phases of this workflow a patch may have before only a person follows up into it; 1 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_phases: Option<NonZeroU32>,
    /// How the patch's Conductor is set up and which milestone notes it gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conductor: Option<ConductorSpec>,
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

/// A workflow file with its steps and edges still raw tables.
///
/// Steps are read in a second pass, kind first, because serde's tagged enums
/// buffer their content and lose both unknown keys' paths and
/// `deny_unknown_fields`. Edges are read in a second pass so an old
/// `loop_cap` gets a hint, not just "unknown field".
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowFile {
    name: String,
    start: StepId,
    #[serde(default)]
    max_runs: Option<NonZeroU32>,
    #[serde(default)]
    max_phases: Option<NonZeroU32>,
    #[serde(default, deserialize_with = "table")]
    conductor: Option<ConductorSpec>,
    #[serde(default)]
    step: Vec<toml::Table>,
    #[serde(default)]
    edge: Vec<toml::Table>,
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
            .map(|(index, table)| read_step(&format!("step[{index}]"), table))
            .collect::<Result<Vec<_>, _>>()?;
        let edges = raw
            .edge
            .into_iter()
            .enumerate()
            .map(|(index, table)| read_edge(&format!("edge[{index}]"), table))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            name: raw.name,
            start: raw.start,
            max_runs: raw.max_runs,
            max_phases: raw.max_phases,
            conductor: raw.conductor,
            steps,
            edges,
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

/// A step's raw table: TOML in a workflow file, a JSON object in a stored
/// patch event. Both are read the same way, kind first.
pub(super) trait StepTable {
    /// What a key's value or the whole table deserializes from.
    type Value;

    /// Takes `kind` out, leaving the kind's settings.
    fn take_kind(&mut self) -> Option<Self::Value>;

    /// True when the step still has the old `devices.permissions`, which
    /// became the step's own `permissions` (D49).
    fn has_permissions_device(&self) -> bool;

    /// The table as a value, to deserialize the settings from.
    fn into_value(self) -> Self::Value;

    /// Deserializes `value`, which sits at path `at`; a failure reports the
    /// full path to the bad key.
    fn deserialize_at<T: DeserializeOwned>(
        at: &str,
        value: Self::Value,
    ) -> Result<T, WorkflowError>;
}

impl StepTable for toml::Table {
    type Value = toml::Value;

    fn take_kind(&mut self) -> Option<toml::Value> {
        self.remove("kind")
    }

    fn has_permissions_device(&self) -> bool {
        self.get("devices")
            .and_then(toml::Value::as_table)
            .is_some_and(|devices| devices.contains_key("permissions"))
    }

    fn into_value(self) -> toml::Value {
        toml::Value::Table(self)
    }

    fn deserialize_at<T: DeserializeOwned>(
        at: &str,
        value: toml::Value,
    ) -> Result<T, WorkflowError> {
        deserialize_at(at, value)
    }
}

/// Reads one step table at path `at` (`step[0]`): its `kind`, then that
/// kind's settings.
pub(super) fn read_step<S: StepTable>(at: &str, mut table: S) -> Result<Step, WorkflowError> {
    let Some(kind) = table.take_kind() else {
        return Err(WorkflowError::Shape {
            path: at.to_string(),
            message: "missing field `kind`".to_string(),
        });
    };
    let kind: StepKind = S::deserialize_at(&format!("{at}.kind"), kind)?;
    if table.has_permissions_device() {
        return Err(WorkflowError::Shape {
            path: format!("{at}.devices.permissions"),
            message: "the Permissions device is gone: write \
                      `permissions = { allow = [...], ask = [...], deny = [...] }` on the step, \
                      in the harness's own rule syntax"
                .to_string(),
        });
    }
    let settings = table.into_value();
    let step = match kind {
        StepKind::Agent => Step::Agent(S::deserialize_at(at, settings)?),
        StepKind::Shell => Step::Shell(S::deserialize_at(at, settings)?),
        StepKind::Route => Step::Route(S::deserialize_at(at, settings)?),
        StepKind::Fanout => Step::Fanout(S::deserialize_at(at, settings)?),
    };
    Ok(step)
}

/// Reads one edge table at path `at` (`edge[0]`); an old `loop_cap` fails
/// with a pointer to `max_runs` (D22).
fn read_edge(at: &str, table: toml::Table) -> Result<Edge, WorkflowError> {
    if table.contains_key("loop_cap") {
        return Err(WorkflowError::Shape {
            path: format!("{at}.loop_cap"),
            message: "edges have no loop cap any more: set `max_runs` on the step it enters, \
                      or on the workflow"
                .to_string(),
        });
    }
    deserialize_at(at, toml::Value::Table(table))
}

/// Reads an optional table, and only a table: serde would read a struct from
/// an array too, one field per item. For `deserialize_with` with `default`.
pub(crate) fn table<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Table<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Table<T> {
        type Value = Option<T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a table")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Option<T>, A::Error> {
            T::deserialize(MapAccessDeserializer::new(map)).map(Some)
        }

        // A stored JSON `null` reads as absent, as it did for a plain `Option`.
        fn visit_unit<E: serde::de::Error>(self) -> Result<Option<T>, E> {
            Ok(None)
        }
    }

    deserializer.deserialize_any(Table(PhantomData))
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
pub(super) fn join_path(at: &str, rest: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StepMode, Workflow};

    #[test]
    fn workflow_rejects_a_workdir_table() {
        let text = "name = \"W\"\nstart = \"a\"\n\n[workdir]\nsetup = \"pnpm install\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\n";

        let error = WorkflowFile::read(text).err();

        match error {
            Some(WorkflowError::Shape { message, .. }) => {
                assert!(message.contains("unknown field `workdir`"), "{message}");
            }
            other => panic!("expected an unknown field, got {other:?}"),
        }
    }

    fn read_steps(steps: &str) -> Result<Workflow, WorkflowError> {
        let text = format!("name = \"W\"\nstart = \"a\"\n\n{steps}");
        Workflow::from_toml(crate::WorkflowId::new("w").unwrap(), &text)
    }

    fn agent_mode(workflow: &Workflow) -> StepMode {
        match &workflow.steps[0] {
            Step::Agent(step) => step.mode,
            other => panic!("expected an agent step, got {other:?}"),
        }
    }

    #[test]
    fn a_step_without_mode_now_runs_interactive() {
        let agent =
            read_steps("[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"claude-code\"\n")
                .unwrap();
        let route =
            read_steps("[[step]]\nid = \"a\"\nkind = \"route\"\nharness = \"claude-code\"\n")
                .unwrap();

        assert_eq!(agent_mode(&agent), StepMode::Interactive);
        match &route.steps[0] {
            Step::Route(step) => assert_eq!(step.mode, StepMode::Interactive),
            other => panic!("expected a route step, got {other:?}"),
        }
    }

    #[test]
    fn mode_headless_still_runs_headless() {
        let workflow = read_steps(
            "[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"headless\"\n",
        )
        .unwrap();

        assert_eq!(agent_mode(&workflow), StepMode::Headless);
    }

    #[test]
    fn mode_headless_is_written_and_interactive_left_out() {
        let step = "[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"claude-code\"\n";
        let read = |mode: &str| read_steps(&format!("{step}{mode}")).unwrap();
        let unmarked = read("");
        let interactive = read("mode = \"interactive\"\n");
        let headless = read("mode = \"headless\"\n");

        let written = |workflow: &Workflow| serde_json::to_string(&workflow.steps).unwrap();

        assert!(
            !written(&interactive).contains("mode"),
            "{}",
            written(&interactive)
        );
        assert!(
            written(&headless).contains(r#""mode":"headless""#),
            "{}",
            written(&headless)
        );
        assert_eq!(interactive.fingerprint(), unmarked.fingerprint());
        assert_ne!(headless.fingerprint(), unmarked.fingerprint());
    }

    #[test]
    fn mode_interactive_parses_on_agent_and_route_steps() {
        let agent = read_steps(
            "[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"interactive\"\n",
        )
        .unwrap();
        let route = read_steps(
            "[[step]]\nid = \"a\"\nkind = \"route\"\nharness = \"claude-code\"\nmode = \"interactive\"\n",
        )
        .unwrap();
        let sideways = read_steps(
            "[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"claude-code\"\nmode = \"sideways\"\n",
        );

        assert_eq!(agent_mode(&agent), StepMode::Interactive);
        match &route.steps[0] {
            Step::Route(step) => assert_eq!(step.mode, StepMode::Interactive),
            other => panic!("expected a route step, got {other:?}"),
        }
        match sideways {
            Err(WorkflowError::Shape { message, .. }) => {
                assert!(message.contains("sideways"), "{message}");
            }
            other => panic!("expected a shape error, got {other:?}"),
        }
    }

    #[test]
    fn mode_on_a_shell_step_is_a_diagnostic() {
        let error = read_steps(
            "[[step]]\nid = \"a\"\nkind = \"shell\"\ncommand = \"true\"\nmode = \"interactive\"\n",
        )
        .err();

        match error {
            Some(WorkflowError::Shape { path, message }) => {
                assert!(path.contains("mode"), "{path}");
                assert!(message.contains("unknown field `mode`"), "{message}");
            }
            other => panic!("expected an unknown field, got {other:?}"),
        }
    }
}
