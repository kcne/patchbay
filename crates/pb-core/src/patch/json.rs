//! Patch events as stored JSON (D8, D25): `{"type", "v", ...fields}`.

use serde_json::Value;
use thiserror::Error;

use super::PatchEvent;
use crate::{Diagnostic, WorkflowFingerprint};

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
    #[error("the patch's workflow doesn't validate: {} diagnostics", .0.len())]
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
        todo!()
    }

    /// Reads a stored event (D25: `v` must be 1); re-validates PatchCreated's
    /// workflow and checks its fingerprint.
    pub fn from_json(_value: Value) -> Result<Self, EventReadError> {
        todo!()
    }
}
