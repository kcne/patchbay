//! The patch's Conductor as a Claude Code launch (#441, D53): one interactive
//! session that owns the patch, on a new `--session-id` or `--resume`.

use std::path::Path;

use pb_core::{Autonomy, Effort, SessionId};
use serde_json::{Value, json};

use super::{LaunchSpec, RunSettings, effort_name, permission_mode, strings};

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

/// What the Conductor is told it is, on every launch.
const ABOUT: &str = "You are this patch's Conductor: the one conversation that owns the \
patch for its whole life. The person talks to you here. Act on the patch only \
when the person asks.";

/// Added while a workflow phase runs: its steps edit, the Conductor directs.
const DIRECTS: &str = "A workflow is running this patch. You direct it and \
do not edit files: its steps do the editing, each in its own terminal.";

/// The launch spec of the Conductor: interactive Claude Code in the patch's
/// workdir, with the hooks of an interactive run. The daemon adds its token.
pub fn conductor(run: &ConductorRun<'_>) -> LaunchSpec {
    let mut args = if run.resume {
        strings(&["--resume", run.session.as_str()])
    } else {
        strings(&["--session-id", run.session.as_str()])
    };
    if let Some(model) = run.model {
        args.extend(strings(&["--model", model]));
    }
    if let Some(effort) = run.effort {
        args.extend(strings(&["--effort", effort_name(effort)]));
    }
    args.extend(strings(&[
        "--permission-mode",
        permission_mode(run.autonomy),
        "--settings",
        &run.settings.to_string_lossy(),
    ]));
    let prompt = if run.workflow {
        format!("{ABOUT} {DIRECTS}")
    } else {
        ABOUT.to_string()
    };
    args.extend(strings(&["--append-system-prompt", &prompt]));
    if !run.message.trim().is_empty() {
        args.extend(strings(&["--", run.message]));
    }
    let mut env = vec![
        ("CARGO_BUILD_JOBS".to_string(), run.jobs.to_string()),
        ("NEXTEST_TEST_THREADS".to_string(), run.jobs.to_string()),
    ];
    if let Some(socket) = run.socket {
        env.push((
            "PATCHBAY_SOCKET".to_string(),
            socket.to_string_lossy().into_owned(),
        ));
    }
    LaunchSpec {
        program: run.claude.to_path_buf(),
        args,
        env,
        cwd: run.workdir.to_path_buf(),
    }
}

/// An interactive run's settings plus the `UserPromptSubmit` hook, which tells
/// the daemon a turn started.
pub fn conductor_settings(input: &RunSettings<'_>) -> Value {
    let mut file = super::settings(input);
    if let Some(patchbay) = input.patchbay {
        file["hooks"]["UserPromptSubmit"] = json!([{"hooks": [{
            "type": "command",
            "command": format!("{} hook user-prompt-submit", super::run_settings::shell_quoted(&patchbay.to_string_lossy())),
        }]}]);
    }
    file
}
