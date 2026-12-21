//! The patch's Conductor as a Claude Code launch (#441, D53): one interactive
//! session that owns the patch, on a new `--session-id` or `--resume`.

use std::path::Path;

use pb_core::{Autonomy, Effort, SessionId};
use serde_json::Value;

use super::{LaunchSpec, RunSettings};

/// Everything the Conductor's launch starts from.
#[derive(Debug, Clone)]
pub struct ConductorRun<'a> {
    /// The Conductor's session: new on the first launch, the one to go on in
    /// when `resume`.
    pub session: &'a SessionId,
    /// `--resume` the session instead of starting it.
    pub resume: bool,
    /// The first message, the brief; empty when it resumes or has none.
    pub message: &'a str,
    /// The patch's workdir.
    pub workdir: &'a Path,
    /// The patch's autonomy.
    pub autonomy: Autonomy,
    /// The session driver's model; none is the person's default.
    pub model: Option<&'a str>,
    /// The session driver's effort.
    pub effort: Option<Effort>,
    /// A workflow phase is under way: the Conductor directs and edits no
    /// files, its step runs do.
    pub workflow: bool,
    /// Build jobs and test threads its commands may use.
    pub jobs: u32,
    /// The `claude` program.
    pub claude: &'a Path,
    /// Its generated settings file, see [`conductor_settings`].
    pub settings: &'a Path,
    /// The daemon's socket, `PATCHBAY_SOCKET`.
    pub socket: Option<&'a Path>,
}

/// The launch spec of the Conductor.
pub fn conductor(_run: &ConductorRun<'_>) -> LaunchSpec {
    todo!()
}

/// An interactive run's settings plus the `UserPromptSubmit` hook, which tells
/// the daemon a turn started.
pub fn conductor_settings(_input: &RunSettings<'_>) -> Value {
    todo!()
}
