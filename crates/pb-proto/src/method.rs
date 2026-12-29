//! The methods of M0 with their params and results.

use pb_core::{AskId, Autonomy, HarnessId, PatchId, RunKey, StepId, TerminalId, TerminalKind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::subscribe::{Subscribe, Unsubscribe};
use crate::version::ProtocolVersion;
use crate::view::{AskView, PatchSummary};

/// Every method's name on the wire, in the order of `Method`.
pub(crate) const METHOD_NAMES: [&str; 27] = [
    "initialize",
    "patch.start",
    "patch.list",
    "patch.get",
    "patch.handoff",
    "patch.diff",
    "workflow.list",
    "patch.pause",
    "patch.resume",
    "patch.close",
    "patch.reopen",
    "patch.forget",
    "patch.continue",
    "patch.follow_up",
    "patch.interrupt",
    "patch.rename",
    "ask.list",
    "ask.answer",
    "subscribe",
    "unsubscribe",
    "terminal.input",
    "terminal.resize",
    "terminal.open",
    "terminal.close",
    "conductor.open",
    "conductor.close",
    "run.hook",
];

/// The methods that take no params.
pub(crate) const UNIT_METHODS: [&str; 4] = [
    "patch.list",
    "ask.list",
    "conductor.open",
    "conductor.close",
];

/// A typed call, `{"method": "patch.get", "params": {...}}`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", content = "params")]
pub enum Method {
    /// The first call of every connection. Result: `InitializeResult`.
    #[serde(rename = "initialize")]
    Initialize(InitializeParams),
    /// Creates the workdir and starts the first phase. Result: `PatchStarted`.
    #[serde(rename = "patch.start")]
    PatchStart(PatchStart),
    /// Every patch. Result: `PatchList`.
    #[serde(rename = "patch.list")]
    PatchList,
    /// One patch with its steps, runs and asks. Result: `PatchView`.
    #[serde(rename = "patch.get")]
    PatchGet { patch: PatchId },
    /// A run's handoff text, read by the daemon (D48): a read, so operators
    /// and observers may call it (D47). Result: `Handoff`.
    #[serde(rename = "patch.handoff")]
    PatchHandoff { patch: PatchId, run: RunKey },
    /// What a run changed, or with no run what the whole phase did, from the
    /// restore points: a read (D47). Result: `DiffView`.
    #[serde(rename = "patch.diff")]
    PatchDiff(PatchDiff),
    /// The repo's workflows, as `patch.start` would read them: a read (D47).
    /// Result: `WorkflowList`.
    #[serde(rename = "workflow.list")]
    WorkflowList { repo: String },
    /// Anyone may pause a patch. Result: `PatchSummary`.
    #[serde(rename = "patch.pause")]
    PatchPause { patch: PatchId },
    /// Restores a paused patch's wants. Result: `PatchSummary`.
    #[serde(rename = "patch.resume")]
    PatchResume { patch: PatchId },
    /// Closes a patch: the answer to its open `next` ask, else a close with no
    /// ask (D39). Result: `PatchSummary`.
    #[serde(rename = "patch.close")]
    PatchClose(PatchClose),
    /// Reopens a closed patch that kept its workdir. Result: `PatchSummary`.
    #[serde(rename = "patch.reopen")]
    PatchReopen { patch: PatchId },
    /// Forgets a closed patch whose workdir is gone: its log, recordings and
    /// restore points are removed. Result: `Empty`.
    #[serde(rename = "patch.forget")]
    PatchForget { patch: PatchId },
    /// The next message of a finished phase, with no ask: Continue with a
    /// text. Result: `PatchSummary`.
    #[serde(rename = "patch.continue")]
    PatchContinue(PatchContinue),
    /// Starts the next phase from the patch's newest handoff: the workflow
    /// named, else a session on the patch's Conductor (D53). Result:
    /// `PatchSummary`.
    #[serde(rename = "patch.follow_up")]
    PatchFollowUp(PatchFollowUp),
    /// Sends the harness's own interrupt to a patch's live agent runs (D37):
    /// the turn ends and the run stays live; a headless run's process ends. A
    /// session run that waits for an earlier turn of the Conductor ends that
    /// turn, which records nothing.
    /// Result: `Empty`.
    #[serde(rename = "patch.interrupt")]
    PatchInterrupt(PatchInterrupt),
    /// Gives the patch its title (D53). Result: `PatchSummary`.
    #[serde(rename = "patch.rename")]
    PatchRename(PatchRename),
    /// The open asks. Result: `AskList`.
    #[serde(rename = "ask.list")]
    AskList,
    /// Answers an ask. Result: `Empty`.
    #[serde(rename = "ask.answer")]
    AskAnswer(AskAnswer),
    /// Starts pushing `event` notifications. Result: `Empty`.
    #[serde(rename = "subscribe")]
    Subscribe(Subscribe),
    /// Stops pushing the topics to this connection. Result: `Empty`.
    #[serde(rename = "unsubscribe")]
    Unsubscribe(Unsubscribe),
    /// Types into a live interactive run's terminal. Result: `Empty`.
    #[serde(rename = "terminal.input")]
    TerminalInput(TerminalInput),
    /// Resizes a live interactive run's terminal; the last resize wins.
    /// Result: `Empty`.
    #[serde(rename = "terminal.resize")]
    TerminalResize(TerminalResize),
    /// Opens a patch terminal of the patch (D54): a shell tab, `$SHELL` in its
    /// workdir. Only `kind: shell` is taken from a client. Result:
    /// `TerminalOpenedResult`.
    #[serde(rename = "terminal.open")]
    TerminalOpen(TerminalOpen),
    /// Kills a shell tab. Result: `Empty`.
    #[serde(rename = "terminal.close")]
    TerminalClose(TerminalClose),
    /// Opens the main Conductor (D56), or returns the open one: the one
    /// harness session of the daemon's that belongs to no patch. Result:
    /// `TerminalOpenedResult`.
    #[serde(rename = "conductor.open")]
    ConductorOpen,
    /// Ends the main Conductor's session; the next open starts a fresh one.
    /// Closing a closed one changes nothing. Result: `Empty`.
    #[serde(rename = "conductor.close")]
    ConductorClose,
    /// A harness's hook payload, forwarded as read; a worker method (D47).
    /// Result: `RunHookResult`.
    #[serde(rename = "run.hook")]
    RunHook(RunHookParams),
}

/// Interrupts one live run of a patch, or every live one.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchInterrupt {
    pub patch: PatchId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunKey>,
}

impl PatchInterrupt {
    pub fn new(patch: PatchId, run: Option<RunKey>) -> Self {
        Self { patch, run }
    }
}

/// `terminal.input` params.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalInput {
    pub terminal: TerminalId,
    /// What to type, base64 as a frame's `bytes_b64`: keystrokes are bytes.
    pub bytes: String,
}

impl TerminalInput {
    pub fn new(terminal: TerminalId, bytes: impl Into<String>) -> Self {
        Self {
            terminal,
            bytes: bytes.into(),
        }
    }
}

/// `terminal.resize` params.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalResize {
    pub terminal: TerminalId,
    /// At least 1.
    #[schemars(range(min = 1))]
    pub rows: u16,
    /// At least 1.
    #[schemars(range(min = 1))]
    pub columns: u16,
}

impl TerminalResize {
    pub fn new(terminal: TerminalId, rows: u16, columns: u16) -> Self {
        Self {
            terminal,
            rows,
            columns,
        }
    }
}

/// `terminal.open` params.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalOpen {
    pub patch: PatchId,
    pub kind: TerminalKind,
}

impl TerminalOpen {
    pub fn new(patch: PatchId, kind: TerminalKind) -> Self {
        Self { patch, kind }
    }
}

/// `terminal.open` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalOpenedResult {
    pub terminal: TerminalId,
}

/// `terminal.close` params.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TerminalClose {
    pub terminal: TerminalId,
}

impl TerminalClose {
    pub fn new(terminal: TerminalId) -> Self {
        Self { terminal }
    }
}

/// `run.hook` params: a harness's hook payload, forwarded as read (worker method, D47).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunHookParams {
    pub harness: HarnessId,
    /// The hook's name as the CLI spells it: `stop`, `permission-request`.
    pub event: String,
    /// What the harness wrote on the hook's stdin, unchanged.
    pub payload: serde_json::Value,
}

impl RunHookParams {
    pub fn new(harness: HarnessId, event: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            harness,
            event: event.into(),
            payload,
        }
    }
}

/// `run.hook` result: what to print for the harness, if anything.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunHookResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<serde_json::Value>,
}

impl RunHookResult {
    pub fn new(reply: Option<serde_json::Value>) -> Self {
        Self { reply }
    }
}

/// `initialize` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InitializeParams {
    /// Who is calling: `patchbay-app`, `patchbay-cli`.
    pub client: String,
    pub protocol_version: ProtocolVersion,
    /// For a daemon reached over a network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// `initialize` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InitializeResult {
    /// The daemon's build; a client only warns when it differs from its own.
    pub daemon_version: String,
    pub protocol_version: ProtocolVersion,
}

/// A workflow's text and where it was read, so a remote daemon never reads
/// the client's disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkflowSource {
    pub text: String,
    pub path: String,
}

/// `workflow.list` result: the repo's workflows by id.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkflowList {
    pub workflows: Vec<WorkflowEntry>,
}

impl WorkflowList {
    pub fn new(workflows: Vec<WorkflowEntry>) -> Self {
        Self { workflows }
    }
}

/// One workflow file of a repo.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkflowEntry {
    /// The file stem.
    pub id: String,
    /// The workflow's display label; absent when the file has an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What `patch.start` takes back as its `workflow`.
    pub source: WorkflowSource,
    /// Validation warnings, one line each, as the CLI prints them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Why it can't be used: it doesn't read, parse or validate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl WorkflowEntry {
    /// An entry with no name, warnings or error yet.
    pub fn new(id: impl Into<String>, source: WorkflowSource) -> Self {
        Self {
            id: id.into(),
            name: None,
            source,
            warnings: Vec::new(),
            error: None,
        }
    }
}

/// `patch.handoff` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Handoff {
    pub text: String,
}

/// `patch.diff` params.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchDiff {
    pub patch: PatchId,
    /// A run of the current phase: its restore point to where it last ended,
    /// else to the next run's, else to the workdir. Else the phase's whole diff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunKey>,
    /// The patch's final diff: everything it changes against the commit its
    /// branch was at when the patch opened, uncommitted and untracked files
    /// included. On a branch taken over with `reuse_branch`, the commits
    /// already there are left out. Not with `run`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub base: bool,
}

impl PatchDiff {
    pub fn new(patch: PatchId, run: Option<RunKey>) -> Self {
        Self {
            patch,
            run,
            base: false,
        }
    }

    /// The patch's final diff.
    pub fn final_diff(patch: PatchId) -> Self {
        Self {
            patch,
            run: None,
            base: true,
        }
    }
}

/// `patch.diff` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffView {
    /// False when the run has no restore point (a shell step in a `dir`
    /// workdir): there is nothing to compare, and the rest is empty.
    pub recorded: bool,
    /// Each changed file, in path order; complete even when `unified` is cut.
    pub files: Vec<FileChange>,
    /// The changes as a unified diff.
    pub unified: String,
    /// `unified` stopped at the daemon's size cap.
    pub cut: bool,
}

impl DiffView {
    /// What a run with no restore point answers.
    pub fn unrecorded() -> Self {
        Self {
            recorded: false,
            files: Vec::new(),
            unified: String::new(),
            cut: false,
        }
    }
}

/// One file's change in a `DiffView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileChange {
    /// Relative to the workdir.
    pub path: String,
    /// Lines added; absent for a binary file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    /// Lines removed; absent for a binary file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<u32>,
}

/// `patch.start` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchStart {
    /// The repo's path on the daemon's disk.
    pub repo: String,
    /// Else a session on Claude Code with the user's default model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowSource>,
    pub brief: String,
    /// Else the daemon names the patch from its brief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Else `pb/<patch-name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Use `branch` as it is, checked out in a fresh worktree, instead of
    /// making a new one: a local branch, or `origin/<branch>`, which it tracks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reuse_branch: bool,
    /// Else the daemon's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<Autonomy>,
}

/// `patch.continue` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchContinue {
    pub patch: PatchId,
    pub text: String,
}

/// `patch.rename` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchRename {
    pub patch: PatchId,
    /// One line of 1 to 80 characters, trimmed.
    pub title: String,
}

/// `patch.follow_up` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchFollowUp {
    pub patch: PatchId,
    /// Else a session on the patch's Conductor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowSource>,
    pub text: String,
}

/// `patch.start` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchStarted {
    pub patch: PatchId,
}

/// `patch.list` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PatchList {
    pub patches: Vec<PatchSummary>,
}

/// `ask.list` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AskList {
    pub asks: Vec<AskView>,
}

/// The result of a method that returns nothing: `{}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Empty {}

/// `patch.close` params.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PatchClose {
    pub patch: PatchId,
    pub resolution: Resolution,
    pub cleanup: Cleanup,
    /// Resent `true` after an `unfinished_work` refusal.
    #[serde(default)]
    pub confirm: bool,
}

/// `ask.answer` params. Which fields an ask takes depends on its kind (D38).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AskAnswer {
    pub ask: AskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<AnswerAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewAnswer>,
    /// Resent `true` after an `unfinished_work` refusal.
    #[serde(default)]
    pub confirm: bool,
}

/// What a `next` ask's answer does (D38).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnswerAction {
    Continue,
    Rerun {
        from_start: bool,
    },
    GoToStep {
        step: StepId,
    },
    FollowUp {
        /// Else a session on the patch's Conductor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workflow: Option<WorkflowSource>,
    },
    Close {
        resolution: Resolution,
        cleanup: Cleanup,
    },
}

/// How a closed patch ended (D39).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Done,
    Dropped,
}

/// What closing does with the workdir (D39).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Cleanup {
    Keep,
    Delete,
}

/// A person's answer to a `review` ask (D46).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewAnswer {
    Approve,
    /// Asks for changes; the answer's text says which. `fresh` starts a new session.
    Changes {
        fresh: bool,
    },
}
