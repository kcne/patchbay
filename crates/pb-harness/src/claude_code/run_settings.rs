//! The run's generated `--settings` file and the hook payloads it routes to
//! `patchbay hook` (#216).

use std::path::{Path, PathBuf};

use pb_core::Permissions;
use serde::Deserialize;
use serde_json::Value;

/// What the run's settings file holds.
#[derive(Debug, Clone, Copy)]
pub struct RunSettings<'a> {
    /// The absolute `patchbay` binary the hooks call; `None` renders no hooks.
    pub patchbay: Option<&'a Path>,
    /// The step's rules.
    pub permissions: Option<&'a Permissions>,
}

/// The JSON of a run's `--settings` file.
pub fn settings(_input: &RunSettings<'_>) -> Value {
    todo!()
}

/// Claude Code's `Stop` hook input.
#[derive(Debug, Clone, Deserialize)]
pub struct StopInput {
    /// The session the hook fires in.
    pub session_id: String,
    /// True when the run is stopping again after a block.
    pub stop_hook_active: bool,
    /// The session's transcript.
    pub transcript_path: PathBuf,
    /// The session's working directory.
    pub cwd: PathBuf,
}

/// The `Stop` hook's reply when it refuses the stop.
#[derive(Debug, Clone)]
pub struct StopBlock {
    /// What the agent is told.
    pub reason: String,
}

impl StopBlock {
    /// The JSON Claude Code reads.
    pub fn to_json(&self) -> Value {
        todo!()
    }
}

/// Claude Code's `PermissionRequest` hook input.
#[derive(Debug, Clone, Deserialize)]
pub struct PermissionRequestInput {
    /// The session the hook fires in.
    pub session_id: String,
    /// The tool asking.
    pub tool_name: String,
    /// What it was called with.
    pub tool_input: Value,
    /// Rules Claude Code offers to add.
    #[serde(default)]
    pub permission_suggestions: Vec<Value>,
    /// The session's working directory.
    pub cwd: PathBuf,
    /// Claude Code's permission mode.
    pub permission_mode: String,
}

/// The `PermissionRequest` reply.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionReply {
    /// Run the tool.
    Allow,
    /// Refuse it, telling the agent why.
    Deny {
        /// The reason the agent reads.
        message: Option<String>,
    },
}

impl PermissionReply {
    /// The JSON Claude Code reads.
    pub fn to_json(&self) -> Value {
        todo!()
    }
}

/// The ask's text, `Bash: cargo publish`.
pub fn ask_text(_input: &PermissionRequestInput) -> String {
    todo!()
}
