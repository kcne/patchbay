//! patchbay: start, status, asks, answer, pause and resume drive the daemon
//! (spawning it when none runs); tui shows its patches and asks live; report
//! records a run's outcome.

mod answer;
mod attach;
mod daemon;
mod hook;
mod mcp;
mod naming;
mod recording;
mod show;
mod statusline;
mod workflow;

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use pb_harness::report_file::{self, Report, ReportError};
use pb_proto::{
    AskList, Cleanup, Empty, Method, PatchClose, PatchList, PatchRename, PatchStart, PatchStarted,
    PatchStatus, PatchSummary, Resolution,
};

use pb_client::{CallError, Client};

/// Patchbay from the terminal.
#[derive(Parser)]
#[command(name = "patchbay", version = pb_proto::build())]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Report this run's outcome; works only inside a run Patchbay started.
    Report {
        /// One of the run's outcomes (`PATCHBAY_OUTCOMES`).
        #[arg(long)]
        outcome: String,
    },
    /// Starts a patch on the daemon, spawning the daemon if none runs; prints the patch id.
    Start(StartArgs),
    /// Lists the open patches, with their open asks and why a stuck one is stuck.
    Status {
        /// Closed patches too.
        #[arg(long)]
        all: bool,
    },
    /// Lists the open asks.
    Asks,
    /// Answers an ask: `answer <ask or patch> continue`, `close dropped delete -- why`, `approve`…
    Answer {
        /// Delete a workdir with unfinished work without asking; also read anywhere before `--`.
        #[arg(long)]
        yes: bool,
        /// A patch's name when it has one open ask or has finished, else an ask id or a unique prefix of one.
        ask: String,
        /// What to answer, as the foreground reads it.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        line: Vec<String>,
    },
    /// Opens a live run's terminal in this one; `Ctrl-\` detaches.
    Attach {
        /// A patch's name or a unique prefix of its id.
        #[arg(required_unless_present = "conductor")]
        patch: Option<String>,
        /// A run key, as `p1/build#1`; needed when several runs are live.
        run: Option<String>,
        /// Opens the main Conductor, which belongs to no patch.
        #[arg(long, conflicts_with_all = ["patch", "run"])]
        conductor: bool,
    },
    /// The patches and the ask queue, live, full-screen.
    Tui,
    /// Claude Code's hook for a run: forwards its payload to the daemon and prints the reply.
    Hook { event: hook::HookEvent },
    /// Serves the operator's read tools to an MCP host on stdio.
    Mcp,
    /// Claude Code's statusline: the open asks, then the user's own statusline with `--then-user`.
    Statusline {
        /// Run the statusLine command from the user's settings after ours.
        #[arg(long)]
        then_user: bool,
    },
    /// Controls the daemon.
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Pauses a patch.
    Pause {
        /// A patch's name or a unique prefix of its id.
        patch: String,
    },
    /// Closes a patch, or deletes the workdir a closed patch kept: `close <patch> done delete`.
    /// A closed patch keeps the resolution it closed with.
    Close {
        /// A patch's name or a unique prefix of its id.
        patch: String,
        /// `done` or `dropped`.
        #[arg(value_parser = resolution)]
        resolution: Resolution,
        /// `keep` or `delete` the workdir.
        #[arg(value_parser = cleanup)]
        cleanup: Cleanup,
        /// Delete it even with unfinished work in it.
        #[arg(long)]
        yes: bool,
    },
    /// Forgets a closed patch whose workdir is gone: its log, recordings and restore points.
    Forget {
        /// A patch's name or a unique prefix of its id.
        patch: String,
    },
    /// Resumes a paused or stuck patch.
    Resume {
        /// A patch's name or a unique prefix of its id.
        patch: String,
    },
    /// Gives a patch its title, which the Conductor then leaves alone.
    Rename {
        /// A patch's name or a unique prefix of its id.
        patch: String,
        /// One line of at most 80 characters.
        title: String,
    },
}

impl Command {
    /// The name of a command that changes a patch or the daemon; None for one
    /// that only reads, or serves a harness.
    fn acts(&self) -> Option<&'static str> {
        match self {
            Self::Start(_) => Some("start"),
            Self::Answer { .. } => Some("answer"),
            Self::Attach { .. } => Some("attach"),
            Self::Tui => Some("tui"),
            Self::Daemon { .. } => Some("daemon restart"),
            Self::Pause { .. } => Some("pause"),
            Self::Close { .. } => Some("close"),
            Self::Forget { .. } => Some("forget"),
            Self::Resume { .. } => Some("resume"),
            Self::Rename { .. } => Some("rename"),
            Self::Report { .. }
            | Self::Status { .. }
            | Self::Asks
            | Self::Hook { .. }
            | Self::Mcp
            | Self::Statusline { .. } => None,
        }
    }
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Stops the daemon and starts the installed one; open patches carry on.
    Restart,
}

#[derive(Args)]
struct StartArgs {
    /// `[workflow] <brief>`: the issue or note the patch carries out, and
    /// optionally before it a workflow file or the name of one in
    /// `.patchbay/workflows/`. Without one the patch is a session on Claude Code.
    #[arg(required = true, num_args = 1..=2, value_name = "WORKFLOW BRIEF")]
    words: Vec<String>,
    /// The repo the patch works on; the current directory by default.
    #[arg(long)]
    repo: Option<PathBuf>,
    /// The patch's name; a slug of the brief by default.
    #[arg(long)]
    name: Option<String>,
    /// The patch's branch; `pb/<name>` by default.
    #[arg(long)]
    branch: Option<String>,
    /// Work on `--branch` as it is, a local branch or one last fetched from
    /// origin, checked out in a fresh worktree. Run `git fetch` first for a
    /// branch pushed since.
    #[arg(long, requires = "branch")]
    reuse_branch: bool,
    /// `manual`, `auto` or `bypass`; the daemon's default otherwise.
    #[arg(long)]
    autonomy: Option<String>,
}

/// Why a command didn't do its job.
enum Failure {
    /// The arguments or a name are wrong. Exit 2.
    Usage(String),
    /// The daemon refused or failed. Exit 1.
    Daemon(String),
}

impl Failure {
    fn into_message(self) -> String {
        match self {
            Self::Usage(message) | Self::Daemon(message) => message,
        }
    }
}

impl From<CallError> for Failure {
    fn from(error: CallError) -> Self {
        Self::Daemon(error.to_string())
    }
}

impl From<naming::NotOne> for Failure {
    fn from(error: naming::NotOne) -> Self {
        Self::Usage(error.0)
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Over the CLI it would act as the person, and be recorded so.
    if let Some(name) = cli.command.acts()
        && mcp::inside_a_conductor()
    {
        return failed(
            1,
            name,
            "a Conductor acts through Patchbay's MCP tools, not the CLI; \
             closing and pausing are the person's",
        );
    }
    match cli.command {
        Command::Report { outcome } => report(&outcome),
        // Wrong arguments shouldn't spawn a daemon.
        Command::Start(args) => match start_request(args) {
            Ok(request) => talk("start", |client| start(client, request)),
            Err(message) => failed(USAGE, "start", &message),
        },
        Command::Status { all } => talk("status", |client| status(client, all)),
        Command::Asks => talk("asks", asks),
        Command::Answer { yes, ask, line } => talk("answer", |client| {
            let (line, yes_in_line) = answer::take_yes(line);
            answer::run(client, &ask, &line, yes || yes_in_line)
        }),
        Command::Attach { patch, run, .. } => talk("attach", |client| match patch {
            Some(patch) => attach::run(client, &patch, run.as_deref()),
            None => todo!("#484: attach to the main Conductor"),
        }),
        Command::Tui => match pb_tui::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => failed(1, "tui", &error.to_string()),
        },
        Command::Hook { event } => hook::run(event),
        Command::Statusline { then_user } => statusline(then_user),
        Command::Mcp => match mcp::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => failed(1, "mcp", &message),
        },
        Command::Daemon {
            command: DaemonCommand::Restart,
        } => match daemon::restart() {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(message) => failed(1, "daemon restart", &message),
        },
        Command::Pause { patch } => talk("pause", |client| {
            patch_call(client, &patch, |patch| Method::PatchPause { patch })
        }),
        Command::Close {
            patch,
            resolution,
            cleanup,
            yes,
        } => talk("close", |client| {
            patch_call(client, &patch, |patch| {
                Method::PatchClose(PatchClose {
                    patch,
                    resolution,
                    cleanup,
                    confirm: yes,
                })
            })
        }),
        Command::Forget { patch } => talk("forget", |client| {
            let list: PatchList = client.call(Method::PatchList)?;
            let id = naming::patch(&list.patches, &patch)?.id;
            let _: Empty = client.call(Method::PatchForget { patch: id })?;
            println!("forgot {patch}");
            Ok(())
        }),
        Command::Resume { patch } => talk("resume", |client| {
            patch_call(client, &patch, |patch| Method::PatchResume { patch })
        }),
        // It would be recorded as the person's: an agent has the `title` tool.
        Command::Rename { .. } if mcp::inside_a_run() => failed(
            1,
            "rename",
            "an agent in a patch can't rename as the person",
        ),
        Command::Rename { patch, title } => talk("rename", |client| {
            patch_call(client, &patch, |patch| {
                Method::PatchRename(PatchRename { patch, title })
            })
        }),
    }
}

/// Connects to the daemon and runs `command`, printing why it failed.
fn talk(name: &str, command: impl FnOnce(&mut Client) -> Result<(), Failure>) -> ExitCode {
    let mut client = match Client::connect("patchbay-cli") {
        Ok(client) => client,
        Err(error) => return failed(1, name, &error.to_string()),
    };
    let mine = pb_proto::build();
    let theirs = &client.hello().daemon_version;
    if theirs != mine {
        eprintln!(
            "patchbay: the daemon is {theirs}, this is {mine}; run `patchbay daemon restart`"
        );
    }
    match command(&mut client) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage(message)) => failed(USAGE, name, &message),
        Err(Failure::Daemon(message)) => failed(1, name, &message),
    }
}

/// Prints the statusline; it always exits 0, so Claude Code never shows an error for it.
fn statusline(then_user: bool) -> ExitCode {
    let line = statusline::line(then_user, &statusline::read_stdin());
    println!("{line}");
    ExitCode::SUCCESS
}

fn failed(code: u8, command: &str, message: &str) -> ExitCode {
    eprintln!("patchbay {command}: {message}");
    ExitCode::from(code)
}

/// `start`'s arguments as the daemon wants them, read before connecting.
fn start_request(args: StartArgs) -> Result<PatchStart, String> {
    let repo = match args.repo {
        Some(repo) => repo,
        None => env::current_dir().map_err(|error| format!("no current directory: {error}"))?,
    };
    let repo = repo
        .canonicalize()
        .map_err(|error| format!("{}: {error}", repo.display()))?;
    let (workflow, brief) = match args.words.as_slice() {
        [brief] => (None, brief.clone()),
        [workflow, brief] => (Some(workflow::source(workflow, &repo)?), brief.clone()),
        _ => return Err("start takes `[workflow] <brief>`".to_string()),
    };
    // The daemon's own type reads the name, so it stays one place.
    let autonomy = match args.autonomy {
        Some(name) => Some(
            serde_json::from_value(serde_json::Value::String(name.clone()))
                .map_err(|_| format!("--autonomy: `{name}` is not one of manual, auto, bypass"))?,
        ),
        None => None,
    };
    Ok(PatchStart {
        repo: repo.display().to_string(),
        workflow,
        brief,
        name: args.name,
        branch: args.branch,
        reuse_branch: args.reuse_branch,
        autonomy,
    })
}

fn start(client: &mut Client, request: PatchStart) -> Result<(), Failure> {
    let started: PatchStarted = client.call(Method::PatchStart(request))?;
    println!("{}", started.patch);
    Ok(())
}

fn status(client: &mut Client, all: bool) -> Result<(), Failure> {
    let list: PatchList = client.call(Method::PatchList)?;
    let shown: Vec<&PatchSummary> = list
        .patches
        .iter()
        .filter(|patch| all || patch.status != PatchStatus::Closed)
        .collect();
    println!("{}", show::status(&shown));
    Ok(())
}

fn asks(client: &mut Client) -> Result<(), Failure> {
    let patches: PatchList = client.call(Method::PatchList)?;
    let asks: AskList = client.call(Method::AskList)?;
    if asks.asks.is_empty() {
        println!("no open asks");
    }
    for ask in &asks.asks {
        let name = patches
            .patches
            .iter()
            .find(|patch| patch.id == ask.patch)
            .map_or_else(|| ask.patch.to_string(), |patch| patch.name.clone());
        println!("{}", show::ask(ask, &name));
    }
    Ok(())
}

/// Parses the resolution a patch closes with.
fn resolution(word: &str) -> Result<Resolution, String> {
    match word {
        "done" => Ok(Resolution::Done),
        "dropped" => Ok(Resolution::Dropped),
        _ => Err("`done` or `dropped`".to_string()),
    }
}

/// Parses what a close does with the workdir.
fn cleanup(word: &str) -> Result<Cleanup, String> {
    match word {
        "keep" => Ok(Cleanup::Keep),
        "delete" => Ok(Cleanup::Delete),
        _ => Err("`keep` or `delete`".to_string()),
    }
}

/// Calls `method` on the patch `word` names, and prints where it is.
fn patch_call(
    client: &mut Client,
    word: &str,
    method: impl FnOnce(pb_proto::PatchId) -> Method,
) -> Result<(), Failure> {
    let list: PatchList = client.call(Method::PatchList)?;
    let id = naming::patch(&list.patches, word)?.id;
    let summary: PatchSummary = client.call(method(id))?;
    println!("{}", show::status(&[&summary]));
    Ok(())
}

/// Exit code for a usage error, as clap's own: missing or malformed
/// environment, or an outcome that isn't one.
const USAGE: u8 = 2;

/// Records the outcome next to the run's handoff, where the daemon reads it
/// when the turn ends. Never talks to the daemon.
fn report(outcome: &str) -> ExitCode {
    let (run, handoff, allowed) = match run_env() {
        Ok(env) => env,
        Err(message) => return fail(USAGE, &message),
    };
    let report = match Report::parse(&run, outcome, &allowed) {
        Ok(report) => report,
        Err(ReportError::MalformedRun(error)) => {
            return fail(USAGE, &format!("PATCHBAY_RUN: {error}"));
        }
        // An agent that typed a non-name still needs the list to pick from.
        Err(error @ ReportError::MalformedOutcome(_)) => {
            let hint = report_file::what_to_report(&allowed);
            return fail(USAGE, &format!("{error}; {hint}"));
        }
        Err(error) => return fail(USAGE, &error.to_string()),
    };
    // A run that reports without a handoff stops the patch on a `no handoff` ask.
    if !has_content(&handoff) {
        let message = format!(
            "{} is missing or empty: write your handoff there, then report",
            handoff.display()
        );
        return fail(1, &message);
    }
    if let Err(error) = report_file::write(&handoff, &report) {
        return fail(1, &error.to_string());
    }
    println!("reported {} for {}", report.outcome(), report.run());
    ExitCode::SUCCESS
}

/// Whether `path` is a file with something besides whitespace in it.
fn has_content(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| !text.trim().is_empty())
}

/// `PATCHBAY_RUN`, `PATCHBAY_HANDOFF` and `PATCHBAY_OUTCOMES` (comma-separated),
/// which Patchbay sets for every run it starts.
fn run_env() -> Result<(String, PathBuf, Vec<report_file::Outcome>), String> {
    let missing = |name: &str| {
        format!("{name} is not set: `patchbay report` works only inside a run Patchbay started")
    };
    let run = env::var("PATCHBAY_RUN").map_err(|error| match error {
        env::VarError::NotPresent => missing("PATCHBAY_RUN"),
        env::VarError::NotUnicode(_) => "PATCHBAY_RUN is not a run key".to_string(),
    })?;
    // An empty path would put the report in the current folder, away from any handoff.
    let handoff = env::var_os("PATCHBAY_HANDOFF")
        .filter(|handoff| !handoff.is_empty())
        .ok_or_else(|| missing("PATCHBAY_HANDOFF"))?;
    let outcomes = env::var("PATCHBAY_OUTCOMES").map_err(|error| match error {
        env::VarError::NotPresent => missing("PATCHBAY_OUTCOMES"),
        env::VarError::NotUnicode(_) => "PATCHBAY_OUTCOMES is not a list of outcomes".to_string(),
    })?;
    Ok((
        run,
        PathBuf::from(handoff),
        report_file::parse_outcomes(&outcomes)
            .map_err(|error| format!("PATCHBAY_OUTCOMES: {error}"))?,
    ))
}

fn fail(code: u8, message: &str) -> ExitCode {
    eprintln!("patchbay report: {message}");
    ExitCode::from(code)
}
