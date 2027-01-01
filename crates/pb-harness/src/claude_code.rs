//! Claude Code, headless: the launch spec of an agent or route run
//! (`claude -p`), the continue spec, the per-run `patchbay-worker` plugin that carries
//! the step's skill, the first message, and the parser of `stream-json` lines
//! (#128). Nothing here starts a process; `patchbayd` does (#202).

mod api_error;
mod conductor;
mod question;
mod run_settings;
mod transcript;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use pb_core::{AgentStep, Autonomy, Effort, Outcome, RouteStep, RunKey, SessionId, SkillRef};
use serde_json::Value;

pub use api_error::{ApiError, Recovery, api_error};
pub use conductor::{
    ConductorRun, MainConductorRun, conductor, conductor_settings, main_conductor,
    main_conductor_settings,
};
pub use question::{
    Question, QuestionInput, QuestionOption, ToolRanInput, question_input, question_reply,
    question_text,
};
pub use transcript::{
    QueueStep, Queued, TranscriptInterrupt, TranscriptUsage, TurnLine, TurnStep, is_loop_tick,
    is_notification, is_sent_by_no_person, is_slash_command, transcript_began_turn,
    transcript_interrupts, transcript_refusal, transcript_scheduled, transcript_turns,
    transcript_usage,
};

pub use run_settings::{
    PermissionReply, PermissionRequestInput, RunSettings, SessionRule, StopBlock, StopInput,
    ask_text, session_rule, settings,
};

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
#[non_exhaustive]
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
    /// The first message, see [`first_message`]; on [`continue_session`], the
    /// message sent on, empty for [`CARRY_ON`].
    pub message: &'a str,
    /// The run's workdir.
    pub workdir: &'a Path,
    /// The session id Patchbay picks for the run; on [`Resume::Same`], the
    /// session it goes on in.
    pub session: &'a SessionId,
    /// The patch's autonomy.
    pub autonomy: Autonomy,
    /// The run's key, `PATCHBAY_RUN`.
    pub run: &'a RunKey,
    /// Where the run writes its handoff, `PATCHBAY_HANDOFF`.
    pub handoff: &'a Path,
    /// The outcomes the run may report, `PATCHBAY_OUTCOMES`.
    pub outcomes: &'a [Outcome],
    /// How many build jobs and test threads the run's commands may use,
    /// `CARGO_BUILD_JOBS` and `NEXTEST_TEST_THREADS`; see [`jobs_for`].
    pub jobs: u32,
    /// The per-run plugin folder, see [`run_plugin`]. Give it whenever the step
    /// has a skill: the first message calls `/patchbay-worker:<name>`, which resolves
    /// only through this plugin. Ignored when the step has no skill.
    pub plugin_dir: Option<&'a Path>,
    /// The `claude` program, see [`claude_program`].
    pub claude: &'a Path,
    /// The run's generated settings file, passed as `--settings`.
    pub settings: &'a Path,
    /// The daemon's socket, `PATCHBAY_SOCKET`; none until the daemon listens (#218).
    pub socket: Option<&'a Path>,
}

/// The fewest build jobs and test threads a run gets.
const MIN_JOBS: u32 = 2;

/// A run's share of the machine: `cores` divided by the `running` runs, but
/// never under 2, so parallel patches don't each start a worker per core.
pub fn jobs_for(cores: u32, running: u32) -> u32 {
    (cores / running.max(1)).max(MIN_JOBS)
}

/// The `claude` program: `PATCHBAY_CLAUDE` when set and not empty, else
/// `claude` on the PATH.
pub fn claude_program(patchbay_claude: Option<&OsStr>) -> PathBuf {
    match patchbay_claude {
        Some(program) if !program.is_empty() => PathBuf::from(program),
        _ => PathBuf::from("claude"),
    }
}

/// The launch spec of a headless run of an agent or route step.
pub fn headless(run: &HeadlessRun<'_>) -> LaunchSpec {
    let mut args = strings(&["-p", "--session-id", run.session.as_str()]);
    args.extend(run_flags(run));
    launch(run, args)
}

/// Claude Code as a session in a terminal: the headless launch without `-p`
/// and stream-json. The first message is the last argument; without one the
/// session opens empty and the person types into the terminal.
pub fn interactive(run: &HeadlessRun<'_>) -> LaunchSpec {
    let mut args = strings(&["--session-id", run.session.as_str()]);
    args.extend(shared_flags(run));
    if !run.message.trim().is_empty() {
        args.extend(message_args(run.message));
    }
    launch(run, args)
}

/// An interactive run's Continue: `--resume`, no `-p`, the message as the
/// positional prompt. An empty one sends [`CARRY_ON`]: a session resumed with
/// no prompt waits at it, and the run would be live with nothing working.
pub fn continue_interactive(run: &HeadlessRun<'_>, resume: Resume<'_>) -> LaunchSpec {
    let mut args = resume_args(run, resume);
    args.extend(shared_flags(run));
    args.extend(message_args(or_carry_on(run.message)));
    launch(run, args)
}

/// How a continued run picks up a session.
#[non_exhaustive]
#[derive(Debug, Clone, Copy)]
pub enum Resume<'a> {
    /// An exited run goes on in its own session, the run's `session`.
    Same,
    /// A done run's next run forks `from` into the run's `session`, so
    /// Patchbay picks the fork's id as it does a fresh session's.
    Fork {
        /// The done run's session.
        from: &'a SessionId,
    },
}

/// The message a continued run is sent when the person types none: without a
/// prompt `claude -p --resume` exits at once, and a terminal's sits idle.
pub const CARRY_ON: &str = "Carry on where you left off.";

/// Continues a session from the run's own workdir, with the run's flags and
/// env, so the run stays under its step's autonomy and rules and can still hand
/// off and report. An empty message sends [`CARRY_ON`].
pub fn continue_session(run: &HeadlessRun<'_>, resume: Resume<'_>) -> LaunchSpec {
    let run = &HeadlessRun {
        message: or_carry_on(run.message),
        ..run.clone()
    };
    let mut args = vec!["-p".to_string()];
    args.extend(resume_args(run, resume));
    args.extend(run_flags(run));
    launch(run, args)
}

fn or_carry_on(message: &str) -> &str {
    if message.trim().is_empty() {
        CARRY_ON
    } else {
        message
    }
}

/// `--resume` of a continued run, forking when the session is a done run's.
fn resume_args(run: &HeadlessRun<'_>, resume: Resume<'_>) -> Vec<String> {
    match resume {
        Resume::Same => strings(&["--resume", run.session.as_str()]),
        Resume::Fork { from } => strings(&[
            "--resume",
            from.as_str(),
            "--fork-session",
            "--session-id",
            run.session.as_str(),
        ]),
    }
}

/// The flags every headless run of the step passes, ending with its message.
fn run_flags(run: &HeadlessRun<'_>) -> Vec<String> {
    let mut args = strings(&["--output-format", "stream-json", "--verbose"]);
    args.extend(shared_flags(run));
    // Nobody is there to approve; whatever would prompt is denied.
    args.extend(strings(&["--permission-prompts", "none"]));
    args.extend(message_args(run.message));
    args
}

/// Last, after `--`: a message starting with `-` (a markdown list) would
/// otherwise be read as an option.
fn message_args(message: &str) -> Vec<String> {
    strings(&["--", message])
}

/// The flags a headless and an interactive run share: model, effort,
/// permission mode, settings and plugin.
fn shared_flags(run: &HeadlessRun<'_>) -> Vec<String> {
    let step = run.step;
    let mut args = Vec::new();
    if let Some(model) = step.model() {
        args.extend(strings(&["--model", model]));
    }
    if let Some(effort) = step.effort() {
        args.extend(strings(&["--effort", effort_name(effort)]));
    }
    // Always passed: without it the user's own default mode applies.
    args.extend(strings(&[
        "--permission-mode",
        permission_mode(run.autonomy),
    ]));
    // The step's rules ride in the settings file, not in flags.
    args.extend(strings(&["--settings", &run.settings.to_string_lossy()]));
    if let (Some(_), Some(dir)) = (step.skill(), run.plugin_dir) {
        args.extend(strings(&["--plugin-dir", &dir.to_string_lossy()]));
    }
    args
}

fn launch(run: &HeadlessRun<'_>, args: Vec<String>) -> LaunchSpec {
    let outcomes: Vec<String> = run.outcomes.iter().map(Outcome::to_string).collect();
    let mut env = vec![
        ("PATCHBAY_RUN".to_string(), run.run.to_string()),
        (
            "PATCHBAY_HANDOFF".to_string(),
            run.handoff.to_string_lossy().into_owned(),
        ),
        ("PATCHBAY_OUTCOMES".to_string(), outcomes.join(",")),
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

impl<'a> StepRef<'a> {
    fn model(&self) -> Option<&'a str> {
        match self {
            Self::Agent(step) => step.model.as_deref(),
            Self::Route(step) => step.model.as_deref(),
        }
    }

    fn effort(&self) -> Option<Effort> {
        match self {
            Self::Agent(step) => step.effort,
            Self::Route(step) => step.effort,
        }
    }

    fn skill(&self) -> Option<&'a SkillRef> {
        match self {
            Self::Agent(step) => step.skill.as_ref(),
            Self::Route(step) => step.skill.as_ref(),
        }
    }
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

fn effort_name(effort: Effort) -> &'static str {
    match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        _ => "high",
    }
}

/// Patchbay's autonomy by name onto Claude Code's own permission modes.
fn permission_mode(autonomy: Autonomy) -> &'static str {
    match autonomy {
        Autonomy::Auto => "auto",
        Autonomy::Bypass => "bypassPermissions",
        _ => "manual",
    }
}

/// A file of the per-run plugin.
#[non_exhaustive]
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

/// The files of the per-run `patchbay-worker` plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSpec {
    /// The files to write, paths relative to the plugin folder.
    pub files: Vec<PluginFile>,
}

/// The per-run `patchbay-worker` plugin carrying `skill`, linked from its `folder`.
pub fn run_plugin(skill: &SkillRef, folder: &Path) -> PluginSpec {
    let manifest = serde_json::json!({ "name": "patchbay-worker" });
    PluginSpec {
        files: vec![
            PluginFile::Text {
                path: PathBuf::from(".claude-plugin/plugin.json"),
                text: manifest.to_string(),
            },
            PluginFile::Link {
                path: PathBuf::from("skills").join(skill.name().as_str()),
                target: folder.to_path_buf(),
            },
        ],
    }
}

/// How a run reports its outcome.
#[non_exhaustive]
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

/// How every first message begins: the skill's call with the prompt as its
/// arguments, or the prompt alone, then the brief.
pub fn opening_message(skill: Option<&SkillRef>, prompt: Option<&str>, brief: &str) -> String {
    let mut parts = Vec::new();
    // The skill always runs through the run's plugin, so no other skill of the
    // same name can shadow it.
    match (skill, prompt) {
        (Some(skill), Some(prompt)) => {
            parts.push(format!(
                "/patchbay-worker:{} {prompt}",
                skill.name().as_str()
            ));
        }
        (Some(skill), None) => parts.push(format!("/patchbay-worker:{}", skill.name().as_str())),
        (None, Some(prompt)) => parts.push(prompt.to_string()),
        (None, None) => {}
    }
    parts.push(brief.to_string());
    parts.join("\n\n")
}

/// The first message of a fresh session.
pub fn first_message(input: &FirstMessage<'_>) -> String {
    let mut parts = vec![opening_message(input.skill, input.prompt, input.brief)];
    if let Some(handoff) = input.previous_handoff {
        parts.push(format!("Previous handoff:\n\n{handoff}"));
    }
    if let Some(note) = input.note {
        parts.push(format!("Note from the person:\n\n{note}"));
    }
    if input.earlier_runs {
        parts.push(
            "Earlier runs of this patch left their messages (*.message.md) and \
             handoffs in .patchbay/handoffs/. Read them when you need what they found."
                .to_string(),
        );
    }
    parts.push("Write your handoff to the file at $PATCHBAY_HANDOFF.".to_string());
    parts.push(
        "Run every command in the foreground. Never start a background job or use Monitor: \
         this run exits at the end of your turn and gets no notifications."
            .to_string(),
    );
    parts.push(match input.report {
        ReportRule::Agent => "When you are done, run `patchbay report --outcome success`, or \
             report `fail` if you cannot finish."
            .to_string(),
        ReportRule::Route(outcomes) => {
            let names: Vec<String> = outcomes.iter().map(Outcome::to_string).collect();
            format!(
                "When you have decided, report it with: patchbay report --outcome <{}>",
                names.join("|")
            )
        }
    });
    parts.join("\n\n")
}

/// What Patchbay takes from a stream line.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// The session started.
    SessionStarted {
        /// Claude Code's session id.
        session: SessionId,
        /// Claude Code's version, the init line's `claude_code_version`.
        version: String,
    },
    /// A usage limit was hit.
    LimitReached {
        /// When it resets.
        resets_at: jiff::Timestamp,
    },
}

/// A stream line that is not JSON, or a used line with a missing field.
#[non_exhaustive]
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
    let value: Value = serde_json::from_str(line)?;
    let kind = value["type"].as_str();
    if kind == Some("system") && value["subtype"].as_str() == Some("init") {
        let session = value["session_id"]
            .as_str()
            .and_then(|session| SessionId::new(session).ok())
            .ok_or(StreamError::Missing("session_id"))?;
        let version = value["claude_code_version"]
            .as_str()
            .ok_or(StreamError::Missing("claude_code_version"))?
            .to_string();
        return Ok(Some(Signal::SessionStarted { session, version }));
    }
    if kind == Some("rate_limit_event") {
        let info = &value["rate_limit_info"];
        if info["status"].as_str() != Some("rejected") {
            return Ok(None);
        }
        let resets_at = info["resetsAt"]
            .as_i64()
            .and_then(|seconds| jiff::Timestamp::from_second(seconds).ok())
            .ok_or(StreamError::Missing("resetsAt"))?;
        return Ok(Some(Signal::LimitReached { resets_at }));
    }
    Ok(None)
}
