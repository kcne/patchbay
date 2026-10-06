//! The workflow fingerprint: which form of a workflow a patch ran (D10).

use std::fmt;

use serde::{Deserialize, Serialize};

/// Lowercase hex sha256 of a workflow's normalized model.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkflowFingerprint(String);

impl WorkflowFingerprint {
    /// The fingerprint as 64 lowercase hex digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkflowFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
