//! Claude Code, headless: the launch spec of an agent or route run
//! (`claude -p`), the continue spec, the per-run `patchbay` plugin that carries
//! the step's skill, the first message, and the parser of `stream-json` lines
//! (#128). Nothing here starts a process; `patchbayd` does (#202).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use pb_core::{AgentStep, Autonomy, Outcome, RouteStep, RunKey, SessionId, SkillRef};

/// What to start: program, arguments, environment and working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    /// The `claude` program.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<String>,
    /// Environment variables added to the daemon's own.
    pub env: Vec<(String, String)>,
    /// The run's workdir.
    pub cwd: PathBuf,
}

/// The step a headless run works for: an agent or a route.
#[derive(Debug, Clone, Copy)]
pub enum StepRef<'a> {
    /// An agent step.
    Agent(&'a AgentStep),
    /// A route step.
    Route(&'a RouteStep),
}

/// Everything a headless run starts from.
#[derive(Debug, Clone)]
pub struct HeadlessRun<'a> {
    /// The step being run.
    pub step: StepRef<'a>,
    /// The first message, see [`first_message`].
    pub message: &'a str,
    /// The run's workdir.
    pub workdir: &'a Path,
    /// The session id Patchbay picks for the run.
    pub session: &'a SessionId,
    /// The patch's autonomy.
    pub autonomy: Autonomy,
    /// The run's key, `PATCHBAY_RUN`.
    pub run: &'a RunKey,
    /// Where the run writes its handoff, `PATCHBAY_HANDOFF`.
    pub handoff: &'a Path,
    /// The outcomes the run may report, `PATCHBAY_OUTCOMES`.
    pub outcomes: &'a [Outcome],
    /// The per-run plugin folder, passed when the step has a skill.
    pub plugin_dir: Option<&'a Path>,
    /// The `claude` program, see [`claude_program`].
    pub claude: &'a Path,
}

/// The `claude` program: `PATCHBAY_CLAUDE` when set, else `claude` on the PATH.
pub fn claude_program(patchbay_claude: Option<&OsStr>) -> PathBuf {
    let _ = patchbay_claude;
    todo!()
}

/// The launch spec of a headless run of an agent or route step.
pub fn headless(run: &HeadlessRun<'_>) -> LaunchSpec {
    let _ = run;
    todo!()
}

/// Continues a run's session from its own workdir; `fork` for a done run.
pub fn continue_session(
    session: &SessionId,
    message: Option<&str>,
    workdir: &Path,
    fork: bool,
    claude: &Path,
) -> LaunchSpec {
    let _ = (session, message, workdir, fork, claude);
    todo!()
}

/// A file of the per-run plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginFile {
    /// A file with this text.
    Text {
        /// Path inside the plugin folder.
        path: PathBuf,
        /// The file's content.
        text: String,
    },
    /// A link, so the skill is not copied.
    Link {
        /// Path inside the plugin folder.
        path: PathBuf,
        /// What the link points at.
        target: PathBuf,
    },
}

/// The files of the per-run `patchbay` plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSpec {
    /// The files to write, paths relative to the plugin folder.
    pub files: Vec<PluginFile>,
}

/// The per-run `patchbay` plugin carrying `skill`, linked from its `folder`.
pub fn run_plugin(skill: &SkillRef, folder: &Path) -> PluginSpec {
    let _ = (skill, folder);
    todo!()
}

/// How a run reports its outcome.
#[derive(Debug, Clone, Copy)]
pub enum ReportRule<'a> {
    /// An agent: `success`, or `fail`.
    Agent,
    /// A route: one of the step's custom outcomes.
    Route(&'a [Outcome]),
}

/// What the first message of a fresh session is made of.
#[derive(Debug, Clone)]
pub struct FirstMessage<'a> {
    /// The step's skill.
    pub skill: Option<&'a SkillRef>,
    /// The step's prompt; the skill's arguments when there is a skill.
    pub prompt: Option<&'a str>,
    /// The patch's brief.
    pub brief: &'a str,
    /// The previous run's handoff text.
    pub previous_handoff: Option<&'a str>,
    /// The person's note.
    pub note: Option<&'a str>,
    /// True when the patch has earlier runs.
    pub earlier_runs: bool,
    /// How the run reports.
    pub report: ReportRule<'a>,
}

/// The first message of a fresh session.
pub fn first_message(input: &FirstMessage<'_>) -> String {
    let _ = input;
    todo!()
}

/// What Patchbay takes from a stream line.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// The session started.
    SessionStarted {
        /// Claude Code's session id.
        session: SessionId,
    },
    /// A usage limit was hit.
    LimitReached {
        /// When it resets.
        resets_at: jiff::Timestamp,
    },
}

/// A stream line that is not JSON, or a used line with a missing field.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    /// The line is not JSON.
    #[error("stream line is not JSON: {0}")]
    NotJson(#[from] serde_json::Error),
    /// A line Patchbay uses lacks a field.
    #[error("stream line lacks `{0}`")]
    Missing(&'static str),
}

/// One `stream-json` line; `None` for lines Patchbay doesn't use.
pub fn signal(line: &str) -> Result<Option<Signal>, StreamError> {
    let _ = line;
    todo!()
}
