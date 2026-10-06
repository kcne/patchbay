//! Why a workflow file could not be read or written.

/// A workflow file that could not be read or written.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowError {
    /// The text is not TOML at all.
    #[error("not valid TOML: {message}")]
    Syntax {
        /// What the TOML parser said.
        message: String,
    },
    /// The TOML does not have a workflow's shape: an unknown key, a missing
    /// key or a value of the wrong type.
    #[error("{}", located(path, message))]
    Shape {
        /// Where, as a TOML path like `step[1].modle`; empty for the whole file.
        path: String,
        /// What is wrong there.
        message: String,
    },
    /// The workflow could not be written as TOML.
    #[error("could not write the workflow: {message}")]
    Write {
        /// What the TOML writer said.
        message: String,
    },
}

/// `message`, led by the TOML path it is about, if any.
fn located(path: &str, message: &str) -> String {
    if path.is_empty() {
        message.to_string()
    } else {
        format!("`{path}`: {message}")
    }
}
