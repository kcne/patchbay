//! Patch events as stored JSON (D8, D25): `{"type", "v", ...fields}`.

use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use super::{Branch, Brief, PatchEvent, TerminalKind};
use crate::{
    AskId, AskKind, Autonomy, Diagnostic, EdgeId, Outcome, PatchId, RunNumber, StepId, TerminalId,
    ValidWorkflow, Workflow, WorkflowFingerprint,
};

/// The `v` every patch event is written with and the only one read (D25);
/// older ones go through pb-store's upcasters first.
const VERSION: u64 = 1;

/// Every patch event `type`, so an unknown one is told apart from a
/// malformed known one before `v` is checked.
const TYPES: [&str; 12] = [
    "PatchCreated",
    "WorktreeRequested",
    "WorktreeReady",
    "StepEntered",
    "TerminalRequested",
    "AskRaised",
    "RunStarted",
    "RunFinished",
    "EdgeTaken",
    "LoopCapReached",
    "PatchHalted",
    "PatchCompleted",
];

/// Why a stored patch event couldn't be read.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EventReadError {
    /// No patch event has this `type`.
    #[error("no patch event has type `{0}`")]
    UnknownType(String),
    /// The event has no reader for this `v`.
    #[error("`{event_type}` has no reader for v{v}")]
    UnsupportedVersion { event_type: String, v: u64 },
    /// PatchCreated's workflow no longer validates.
    #[error("the patch's workflow doesn't validate: {}", messages(.0))]
    InvalidWorkflow(Vec<Diagnostic>),
    /// PatchCreated's stored fingerprint isn't its workflow's.
    #[error("stored workflow fingerprint {stored} isn't the workflow's {computed}")]
    FingerprintMismatch {
        stored: WorkflowFingerprint,
        computed: WorkflowFingerprint,
    },
    /// Not an object, `type` or `v` missing, or a field of the wrong shape.
    #[error("malformed {}: {message}", event_type.as_deref().unwrap_or("patch event"))]
    Malformed {
        event_type: Option<String>,
        message: String,
    },
}

impl PatchEvent {
    /// The stored JSON: `type`, `v`, then the event's fields; `at` as RFC 3339.
    pub fn to_json(&self) -> Value {
        // Ids, names, numbers and timestamps all serialize, so this never
        // fails; pb-core doesn't panic.
        let json = serde_json::to_value(StoredEvent::from(self)).unwrap_or(Value::Null);
        // Serde writes `{ <type>: fields }`; stored events are flat.
        let Value::Object(tagged) = json else {
            return Value::Null;
        };
        let Some((event_type, Value::Object(mut fields))) = tagged.into_iter().next() else {
            return Value::Null;
        };
        fields.insert("type".to_string(), Value::from(event_type));
        fields.insert("v".to_string(), Value::from(VERSION));
        Value::Object(fields)
    }

    /// Reads a stored event (D25: `v` must be 1); re-validates PatchCreated's
    /// workflow and checks its fingerprint.
    pub fn from_json(value: Value) -> Result<Self, EventReadError> {
        let Value::Object(mut fields) = value else {
            return Err(malformed(None, "a patch event is a JSON object"));
        };
        let event_type = read_type(&fields)?;
        let v = fields.remove("v");
        match v.as_ref().and_then(Value::as_u64) {
            Some(VERSION) => {}
            Some(v) => return Err(EventReadError::UnsupportedVersion { event_type, v }),
            None => {
                return Err(malformed(
                    Some(event_type),
                    "`v` is missing or not a number",
                ));
            }
        }
        fields.remove("type");
        // Externally tagged, so serde reads the fields without buffering them
        // and an error keeps the path of the field it is about.
        let mut tagged = Map::new();
        tagged.insert(event_type.clone(), Value::Object(fields));
        let stored: StoredEvent = serde_path_to_error::deserialize(Value::Object(tagged))
            .map_err(|error| malformed(Some(event_type.clone()), &located(&event_type, &error)))?;
        stored.into_event()
    }
}

/// The event's `type`, if it is one Patchbay knows.
fn read_type(fields: &Map<String, Value>) -> Result<String, EventReadError> {
    let Some(Value::String(event_type)) = fields.get("type") else {
        return Err(malformed(None, "`type` is missing or not a string"));
    };
    if !TYPES.contains(&event_type.as_str()) {
        return Err(EventReadError::UnknownType(event_type.clone()));
    }
    Ok(event_type.clone())
}

/// The diagnostics' messages, joined for one line.
fn messages(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

fn malformed(event_type: Option<String>, message: &str) -> EventReadError {
    EventReadError::Malformed {
        event_type,
        message: message.to_string(),
    }
}

/// A serde error led by the path of the field it is about, without the
/// event's `type` that leads every path.
fn located(event_type: &str, error: &serde_path_to_error::Error<serde_json::Error>) -> String {
    let path = error.path().to_string();
    match path
        .strip_prefix(event_type)
        .and_then(|p| p.strip_prefix('.'))
    {
        Some(field) => format!("`{field}`: {}", error.inner()),
        None => error.inner().to_string(),
    }
}

/// v1 of every patch event as stored; `PatchEvent` itself has no serde so
/// its shape can change without touching stored events.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum StoredEvent {
    PatchCreated {
        patch: PatchId,
        /// The `Workflow`, re-validated on read.
        workflow: Value,
        workflow_fingerprint: WorkflowFingerprint,
        brief: Brief,
        branch: Branch,
        autonomy: Autonomy,
        at: Timestamp,
    },
    WorktreeRequested {
        branch: Branch,
        at: Timestamp,
    },
    WorktreeReady {
        path: PathBuf,
        branch: Branch,
        at: Timestamp,
    },
    StepEntered {
        step: StepId,
        run: RunNumber,
        at: Timestamp,
    },
    TerminalRequested {
        step: StepId,
        run: RunNumber,
        kind: TerminalKind,
        at: Timestamp,
    },
    AskRaised {
        ask: AskId,
        kind: AskKind,
        step: StepId,
        run: RunNumber,
        text: String,
        at: Timestamp,
    },
    RunStarted {
        terminal: TerminalId,
        step: StepId,
        run: RunNumber,
        at: Timestamp,
    },
    RunFinished {
        step: StepId,
        run: RunNumber,
        outcome: Outcome,
        at: Timestamp,
    },
    EdgeTaken {
        edge: EdgeId,
        outcome: Outcome,
        at: Timestamp,
    },
    LoopCapReached {
        edge: EdgeId,
        at: Timestamp,
    },
    PatchHalted {
        at: Timestamp,
    },
    PatchCompleted {
        at: Timestamp,
    },
}

impl From<&PatchEvent> for StoredEvent {
    fn from(event: &PatchEvent) -> Self {
        match event.clone() {
            PatchEvent::PatchCreated {
                patch,
                workflow,
                workflow_fingerprint,
                brief,
                branch,
                autonomy,
                at,
            } => Self::PatchCreated {
                patch,
                workflow: workflow.workflow().to_json(),
                workflow_fingerprint,
                brief,
                branch,
                autonomy,
                at,
            },
            PatchEvent::WorktreeRequested { branch, at } => Self::WorktreeRequested { branch, at },
            PatchEvent::WorktreeReady { path, branch, at } => {
                Self::WorktreeReady { path, branch, at }
            }
            PatchEvent::StepEntered { step, run, at } => Self::StepEntered { step, run, at },
            PatchEvent::TerminalRequested {
                step,
                run,
                kind,
                at,
            } => Self::TerminalRequested {
                step,
                run,
                kind,
                at,
            },
            PatchEvent::AskRaised {
                ask,
                kind,
                step,
                run,
                text,
                at,
            } => Self::AskRaised {
                ask,
                kind,
                step,
                run,
                text,
                at,
            },
            PatchEvent::RunStarted {
                terminal,
                step,
                run,
                at,
            } => Self::RunStarted {
                terminal,
                step,
                run,
                at,
            },
            PatchEvent::RunFinished {
                step,
                run,
                outcome,
                at,
            } => Self::RunFinished {
                step,
                run,
                outcome,
                at,
            },
            PatchEvent::EdgeTaken { edge, outcome, at } => Self::EdgeTaken { edge, outcome, at },
            PatchEvent::LoopCapReached { edge, at } => Self::LoopCapReached { edge, at },
            PatchEvent::PatchHalted { at } => Self::PatchHalted { at },
            PatchEvent::PatchCompleted { at } => Self::PatchCompleted { at },
        }
    }
}

impl StoredEvent {
    /// The event, with PatchCreated's workflow read and checked.
    fn into_event(self) -> Result<PatchEvent, EventReadError> {
        let event = match self {
            Self::PatchCreated {
                patch,
                workflow,
                workflow_fingerprint,
                brief,
                branch,
                autonomy,
                at,
            } => PatchEvent::PatchCreated {
                patch,
                workflow: Box::new(read_workflow(workflow, &workflow_fingerprint)?),
                workflow_fingerprint,
                brief,
                branch,
                autonomy,
                at,
            },
            Self::WorktreeRequested { branch, at } => PatchEvent::WorktreeRequested { branch, at },
            Self::WorktreeReady { path, branch, at } => {
                PatchEvent::WorktreeReady { path, branch, at }
            }
            Self::StepEntered { step, run, at } => PatchEvent::StepEntered { step, run, at },
            Self::TerminalRequested {
                step,
                run,
                kind,
                at,
            } => PatchEvent::TerminalRequested {
                step,
                run,
                kind,
                at,
            },
            Self::AskRaised {
                ask,
                kind,
                step,
                run,
                text,
                at,
            } => PatchEvent::AskRaised {
                ask,
                kind,
                step,
                run,
                text,
                at,
            },
            Self::RunStarted {
                terminal,
                step,
                run,
                at,
            } => PatchEvent::RunStarted {
                terminal,
                step,
                run,
                at,
            },
            Self::RunFinished {
                step,
                run,
                outcome,
                at,
            } => PatchEvent::RunFinished {
                step,
                run,
                outcome,
                at,
            },
            Self::EdgeTaken { edge, outcome, at } => PatchEvent::EdgeTaken { edge, outcome, at },
            Self::LoopCapReached { edge, at } => PatchEvent::LoopCapReached { edge, at },
            Self::PatchHalted { at } => PatchEvent::PatchHalted { at },
            Self::PatchCompleted { at } => PatchEvent::PatchCompleted { at },
        };
        Ok(event)
    }
}

/// Reads PatchCreated's stored workflow; it must still validate and still
/// have the fingerprint stored beside it.
fn read_workflow(
    workflow: Value,
    stored: &WorkflowFingerprint,
) -> Result<ValidWorkflow, EventReadError> {
    let workflow = Workflow::from_json(workflow).map_err(|error| {
        malformed(
            Some("PatchCreated".to_string()),
            &format!("workflow: {error}"),
        )
    })?;
    let workflow = workflow
        .validate()
        .map_err(EventReadError::InvalidWorkflow)?;
    let computed = workflow.workflow().fingerprint();
    if &computed != stored {
        return Err(EventReadError::FingerprintMismatch {
            stored: stored.clone(),
            computed,
        });
    }
    Ok(workflow)
}
