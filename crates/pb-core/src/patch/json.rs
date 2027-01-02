//! Patch events as stored JSON (D8, D25): `{"type", "v", ...fields}`, one
//! object per line of a patch's log.

use std::num::NonZeroU32;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use super::{
    ActionTaken, Branch, Brief, By, Cleanup, CloseReason, Driver, DriverKind, Effort, HandoffRef,
    Origin, PatchEvent, PatchName, PatchTitle, Resolution, ReviewAnswer, SessionOf, SpawnedBy, Via,
    WantKind, Why, WorkdirSpec,
};
use crate::{
    AskId, AskKind, Autonomy, CommitSha, Diagnostic, EdgeId, HandoffSha, HarnessId, Outcome,
    ParseError, PatchId, PhaseNumber, ReviewScope, RunKey, SessionId, StepId, TerminalId,
    TerminalKind, ValidWorkflow, Workflow, WorkflowError, WorkflowFingerprint, WorkflowId,
};

/// The `v` every patch event is written with and the only one read (D25);
/// older ones go through pb-store's upcasters first.
const VERSION: u64 = 1;

/// Every patch event `type`, so an unknown one is told apart from a
/// malformed known one before `v` is checked.
const TYPES: [&str; 27] = [
    "PatchOpened",
    "PhaseStarted",
    "WorkdirReady",
    "RunSpawned",
    "TerminalStarted",
    "SessionBound",
    "Interrupted",
    "RunExited",
    "RunContinued",
    "OutcomeReported",
    "StopBlocked",
    "HandoffWritten",
    "RunDone",
    "EdgeTaken",
    "AskOpened",
    "Answered",
    "PhaseEnded",
    "PatchClosed",
    "PatchReopened",
    "PatchTitled",
    "PatchPaused",
    "PatchResumed",
    "WorkdirRemoved",
    "ReviewRequested",
    "EffectFailed",
    "TerminalOpened",
    "TerminalClosed",
];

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
    /// PhaseStarted's workflow no longer validates.
    #[error("the phase's workflow doesn't validate: {}", messages(.0))]
    InvalidWorkflow(Vec<Diagnostic>),
    /// PhaseStarted's stored fingerprint isn't its workflow's.
    #[error("stored workflow fingerprint {stored} isn't the workflow's {computed}")]
    FingerprintMismatch {
        stored: WorkflowFingerprint,
        computed: WorkflowFingerprint,
    },
    /// Not an object, `type` or `v` missing, an unknown field, or a field of
    /// the wrong shape; `message` leads with the field's path.
    #[error("malformed {}: {message}", event_type.as_deref().unwrap_or("patch event"))]
    Malformed {
        event_type: Option<String>,
        message: String,
    },
}

impl PatchEvent {
    /// The stored JSON: `type`, `v`, then the event's fields; times as RFC 3339.
    pub fn to_json(&self) -> Value {
        // Every event `decide` emits serializes: `decide` rejects a workdir
        // path that isn't UTF-8, the only field serde can't write. The
        // `null`s below are unreachable; pb-core doesn't panic.
        let json = serde_json::to_value(StoredEvent::from(self)).unwrap_or(Value::Null);
        // Serde writes `{ <type>: fields }`; stored events are flat.
        let Value::Object(tagged) = json else {
            return Value::Null;
        };
        let Some((event_type, Value::Object(mut fields))) = tagged.into_iter().next() else {
            return Value::Null;
        };
        fields.insert("type".to_string(), Value::from(event_type));
        fields.insert("v".to_string(), Value::from(VERSION));
        Value::Object(fields)
    }

    /// Reads a stored event (`v` must be 1); re-validates PhaseStarted's
    /// workflow and checks its fingerprint.
    pub fn from_json(value: Value) -> Result<Self, EventReadError> {
        let Value::Object(mut fields) = value else {
            return Err(malformed(None, "a patch event is a JSON object"));
        };
        let event_type = read_type(&fields)?;
        match fields.remove("v").as_ref().and_then(Value::as_u64) {
            Some(VERSION) => {}
            Some(v) => return Err(EventReadError::UnsupportedVersion { event_type, v }),
            None => {
                return Err(malformed(
                    Some(event_type),
                    "`v` is missing or not a number",
                ));
            }
        }
        fields.remove("type");
        // Externally tagged, so serde reads the fields without buffering them
        // and an error keeps the path of the field it is about.
        let mut tagged = Map::new();
        tagged.insert(event_type.clone(), Value::Object(fields));
        let stored: StoredEvent = serde_path_to_error::deserialize(Value::Object(tagged))
            .map_err(|error| malformed(Some(event_type.clone()), &located(&event_type, &error)))?;
        stored.into_event()
    }
}

/// The event's `type`, if it is one Patchbay knows.
fn read_type(fields: &Map<String, Value>) -> Result<String, EventReadError> {
    let Some(Value::String(event_type)) = fields.get("type") else {
        return Err(malformed(None, "`type` is missing or not a string"));
    };
    if !TYPES.contains(&event_type.as_str()) {
        return Err(EventReadError::UnknownType(event_type.clone()));
    }
    Ok(event_type.clone())
}

/// The diagnostics' messages, joined for one line.
fn messages(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

/// The name of a patch stored without one (before #240): the branch's
/// `pb/<name>`, else the patch id's text.
fn name_from_branch(branch: &Branch, patch: PatchId) -> Result<PatchName, EventReadError> {
    let from_branch = branch
        .as_str()
        .strip_prefix("pb/")
        .and_then(|name| PatchName::new(name).ok());
    match from_branch {
        Some(name) => Ok(name),
        None => PatchName::new(patch.to_string())
            .map_err(|error| malformed(Some("PatchOpened".to_string()), &error.to_string())),
    }
}

fn malformed(event_type: Option<String>, message: &str) -> EventReadError {
    EventReadError::Malformed {
        event_type,
        message: message.to_string(),
    }
}

/// A serde error led by the path of the field it is about, without the
/// event's `type` that leads every path.
fn located(event_type: &str, error: &serde_path_to_error::Error<serde_json::Error>) -> String {
    let path = error.path().to_string();
    match path
        .strip_prefix(event_type)
        .and_then(|p| p.strip_prefix('.'))
    {
        Some(field) => format!("`{field}`: {}", error.inner()),
        None => error.inner().to_string(),
    }
}

/// v1 of every patch event as stored; `PatchEvent` itself has no serde so
/// its shape can change without touching stored events. An `Option` field is
/// written as `null` and must be present on read, so a cut line isn't read as
/// `None`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum StoredEvent {
    PatchOpened {
        patch: PatchId,
        /// Missing in a log written before #240: read from the branch.
        #[serde(default)]
        name: Option<PatchName>,
        brief: Brief,
        workdir: StoredWorkdir,
        branch: Branch,
        autonomy: Autonomy,
        /// Missing in a log written before #485: a person, who alone started
        /// patches then.
        #[serde(default = "person")]
        by: StoredBy,
        /// Written only when a Conductor started the patch, unlike the other
        /// options: missing, as in every log before #527, means none did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<PatchId>,
        at: Timestamp,
    },
    PhaseStarted {
        phase: NonZeroU32,
        driver: StoredDriver,
        /// The `Workflow` in full, re-validated on read; only a workflow
        /// driver has one.
        #[serde(deserialize_with = "Option::deserialize")]
        workflow: Option<Value>,
        #[serde(deserialize_with = "Option::deserialize")]
        workflow_fingerprint: Option<WorkflowFingerprint>,
        origin: StoredOrigin,
        #[serde(deserialize_with = "Option::deserialize")]
        input: Option<String>,
        at: Timestamp,
    },
    WorkdirReady {
        path: PathBuf,
        branch: Branch,
        #[serde(deserialize_with = "Option::deserialize")]
        base: Option<String>,
        at: Timestamp,
    },
    RunSpawned {
        key: StoredKey,
        #[serde(deserialize_with = "Option::deserialize")]
        parent: Option<StoredKey>,
        by: StoredSpawnedBy,
        seq: u32,
        #[serde(deserialize_with = "Option::deserialize")]
        note: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        session: Option<SessionId>,
        at: Timestamp,
    },
    TerminalStarted {
        key: StoredKey,
        terminal: TerminalId,
        #[serde(deserialize_with = "Option::deserialize")]
        restore_point: Option<String>,
        at: Timestamp,
    },
    SessionBound {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<StoredKey>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal: Option<TerminalId>,
        session: SessionId,
        harness: HarnessId,
        version: String,
        cwd: PathBuf,
        at: Timestamp,
    },
    Interrupted {
        key: StoredKey,
        by: StoredBy,
        at: Timestamp,
    },
    RunExited {
        key: StoredKey,
        /// Defaults, unlike the other `Option`s: logs from before #321 have
        /// no `exit`, and a missing one reads as unknown.
        #[serde(default)]
        exit: Option<i32>,
        #[serde(deserialize_with = "Option::deserialize")]
        restore_point: Option<String>,
        at: Timestamp,
    },
    RunContinued {
        key: StoredKey,
        #[serde(deserialize_with = "Option::deserialize")]
        text: Option<String>,
        by: StoredBy,
        at: Timestamp,
    },
    OutcomeReported {
        key: StoredKey,
        outcome: Outcome,
        at: Timestamp,
    },
    StopBlocked {
        key: StoredKey,
        reason: String,
        at: Timestamp,
    },
    HandoffWritten {
        key: StoredKey,
        path: PathBuf,
        sha: String,
        at: Timestamp,
    },
    RunDone {
        key: StoredKey,
        #[serde(deserialize_with = "Option::deserialize")]
        outcome: Option<Outcome>,
        #[serde(deserialize_with = "Option::deserialize")]
        handoff: Option<StoredHandoff>,
        #[serde(deserialize_with = "Option::deserialize")]
        restore_point: Option<String>,
        at: Timestamp,
    },
    EdgeTaken {
        from: StoredKey,
        edge: EdgeId,
        outcome: Outcome,
        at: Timestamp,
    },
    AskOpened {
        ask: AskId,
        kind: AskKind,
        #[serde(deserialize_with = "Option::deserialize")]
        run: Option<StoredKey>,
        #[serde(deserialize_with = "Option::deserialize")]
        why: Option<StoredWhy>,
        text: String,
        choices: Vec<String>,
        at: Timestamp,
    },
    Answered {
        /// Absent when a finished phase took the answer without an ask (#310).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<AskId>,
        #[serde(deserialize_with = "Option::deserialize")]
        choice: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        text: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        action: Option<StoredAction>,
        /// Added with review asks (#142): absent from older answers, and
        /// left out when there is none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review: Option<StoredReview>,
        by: StoredBy,
        via: StoredVia,
        at: Timestamp,
    },
    PhaseEnded {
        phase: NonZeroU32,
        /// Absent when a Close with no ask ended the phase (#235), and from
        /// no older event.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<AskId>,
        at: Timestamp,
    },
    PatchClosed {
        resolution: StoredResolution,
        cleanup: StoredCleanup,
        by: StoredBy,
        reason: StoredCloseReason,
        at: Timestamp,
    },
    PatchReopened {
        phase: NonZeroU32,
        by: StoredBy,
        at: Timestamp,
    },
    PatchTitled {
        title: PatchTitle,
        by: StoredBy,
        at: Timestamp,
    },
    PatchPaused {
        by: StoredBy,
        at: Timestamp,
    },
    PatchResumed {
        by: StoredBy,
        at: Timestamp,
    },
    WorkdirRemoved {
        at: Timestamp,
    },
    ReviewRequested {
        key: StoredKey,
        outcome: Outcome,
        #[serde(deserialize_with = "Option::deserialize")]
        handoff: Option<StoredHandoff>,
        #[serde(deserialize_with = "Option::deserialize")]
        restore_point: Option<String>,
        scope: ReviewScope,
        at: Timestamp,
    },
    EffectFailed {
        want: StoredWantKind,
        error: String,
        at: Timestamp,
    },
    TerminalOpened {
        terminal: TerminalId,
        kind: StoredTerminalKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SessionId>,
        at: Timestamp,
    },
    TerminalClosed {
        terminal: TerminalId,
        at: Timestamp,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredTerminalKind {
    Agent,
    Shell,
    Conductor,
}

impl From<TerminalKind> for StoredTerminalKind {
    fn from(kind: TerminalKind) -> Self {
        match kind {
            TerminalKind::Agent => Self::Agent,
            TerminalKind::Shell => Self::Shell,
            TerminalKind::Conductor => Self::Conductor,
        }
    }
}

impl From<StoredTerminalKind> for TerminalKind {
    fn from(kind: StoredTerminalKind) -> Self {
        match kind {
            StoredTerminalKind::Agent => Self::Agent,
            StoredTerminalKind::Shell => Self::Shell,
            StoredTerminalKind::Conductor => Self::Conductor,
        }
    }
}

/// A run key as its path string, `p1/research#1/reader.2#1`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct StoredKey(RunKey);

impl TryFrom<String> for StoredKey {
    type Error = ParseError;

    fn try_from(key: String) -> Result<Self, Self::Error> {
        key.parse().map(Self)
    }
}

impl From<StoredKey> for String {
    fn from(key: StoredKey) -> Self {
        key.0.to_string()
    }
}

/// A handoff in the log: its file and the hash of its content.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredHandoff {
    path: PathBuf,
    sha: String,
}

// The enum fields are objects tagged by `kind`, so a variant can gain fields
// later without a new `v`.

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredWorkdir {
    Worktree { repo: PathBuf, path: PathBuf },
    ReusedBranch { repo: PathBuf, path: PathBuf },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredDriverKind {
    Workflow { workflow: WorkflowId },
    Session {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredDriver {
    Workflow {},
    Session {
        harness: HarnessId,
        #[serde(deserialize_with = "Option::deserialize")]
        model: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        effort: Option<Effort>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredOrigin {
    Brief {},
    Handoff { run: StoredKey },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredSpawnedBy {
    Graph {},
    Answer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<AskId>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredWhy {
    Ended {
        outcome: Outcome,
    },
    Cap {},
    Exited {},
    Limit {
        /// Always written, `null` when the harness told none.
        #[serde(deserialize_with = "Option::deserialize")]
        resets_at: Option<Timestamp>,
    },
    NoReport {},
    Failed {
        want: StoredWantKind,
    },
    Reopened {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredBy {
    Person {},
    Conductor {},
    MainConductor {},
    Patchbay {},
}

fn person() -> StoredBy {
    StoredBy::Person {}
}

impl From<By> for StoredBy {
    fn from(by: By) -> Self {
        match by {
            By::Person => Self::Person {},
            By::Conductor => Self::Conductor {},
            By::MainConductor => Self::MainConductor {},
            By::Patchbay => Self::Patchbay {},
        }
    }
}

impl From<StoredBy> for By {
    fn from(by: StoredBy) -> Self {
        match by {
            StoredBy::Person {} => Self::Person,
            StoredBy::Conductor {} => Self::Conductor,
            StoredBy::MainConductor {} => Self::MainConductor,
            StoredBy::Patchbay {} => Self::Patchbay,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredAction {
    Continue {},
    Rerun {
        from_start: bool,
    },
    GoToStep {
        step: StepId,
    },
    FollowUp {
        driver: StoredDriverKind,
    },
    Close {
        resolution: StoredResolution,
        cleanup: StoredCleanup,
    },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredReview {
    Approve {},
    Changes { fresh: bool },
}

impl From<ReviewAnswer> for StoredReview {
    fn from(review: ReviewAnswer) -> Self {
        match review {
            ReviewAnswer::Approve => Self::Approve {},
            ReviewAnswer::Changes { fresh } => Self::Changes { fresh },
        }
    }
}

impl From<StoredReview> for ReviewAnswer {
    fn from(review: StoredReview) -> Self {
        match review {
            StoredReview::Approve {} => Self::Approve,
            StoredReview::Changes { fresh } => Self::Changes { fresh },
        }
    }
}

// Closed sets of names, never to carry fields: plain strings.

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredWantKind {
    Workdir,
    Run,
    Ask,
    Restore,
}

impl From<WantKind> for StoredWantKind {
    fn from(want: WantKind) -> Self {
        match want {
            WantKind::Workdir => Self::Workdir,
            WantKind::Run => Self::Run,
            WantKind::Ask => Self::Ask,
            WantKind::Restore => Self::Restore,
        }
    }
}

impl From<StoredWantKind> for WantKind {
    fn from(want: StoredWantKind) -> Self {
        match want {
            StoredWantKind::Workdir => Self::Workdir,
            StoredWantKind::Run => Self::Run,
            StoredWantKind::Ask => Self::Ask,
            StoredWantKind::Restore => Self::Restore,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredResolution {
    Done,
    Dropped,
}

impl From<Resolution> for StoredResolution {
    fn from(resolution: Resolution) -> Self {
        match resolution {
            Resolution::Done => Self::Done,
            Resolution::Dropped => Self::Dropped,
        }
    }
}

impl From<StoredResolution> for Resolution {
    fn from(resolution: StoredResolution) -> Self {
        match resolution {
            StoredResolution::Done => Self::Done,
            StoredResolution::Dropped => Self::Dropped,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredCleanup {
    Keep,
    Delete,
}

impl From<Cleanup> for StoredCleanup {
    fn from(cleanup: Cleanup) -> Self {
        match cleanup {
            Cleanup::Keep => Self::Keep,
            Cleanup::Delete => Self::Delete,
        }
    }
}

impl From<StoredCleanup> for Cleanup {
    fn from(cleanup: StoredCleanup) -> Self {
        match cleanup {
            StoredCleanup::Keep => Self::Keep,
            StoredCleanup::Delete => Self::Delete,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredCloseReason {
    Asked,
    Landed,
}

impl From<CloseReason> for StoredCloseReason {
    fn from(reason: CloseReason) -> Self {
        match reason {
            CloseReason::Asked => Self::Asked,
            CloseReason::Landed => Self::Landed,
        }
    }
}

impl From<StoredCloseReason> for CloseReason {
    fn from(reason: StoredCloseReason) -> Self {
        match reason {
            StoredCloseReason::Asked => Self::Asked,
            StoredCloseReason::Landed => Self::Landed,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredVia {
    App,
    Cli,
    Mcp,
    Terminal,
    Harness,
}

fn stored_key(key: &RunKey) -> StoredKey {
    StoredKey(key.clone())
}

fn stored_sha(sha: &Option<CommitSha>) -> Option<String> {
    sha.as_ref().map(|sha| sha.as_str().to_string())
}

fn commit_sha(sha: Option<String>) -> Option<CommitSha> {
    sha.map(CommitSha::new)
}

fn stored_handoff(handoff: &HandoffRef) -> StoredHandoff {
    StoredHandoff {
        path: handoff.path.clone(),
        sha: handoff.sha.as_str().to_string(),
    }
}

fn handoff(handoff: StoredHandoff) -> HandoffRef {
    HandoffRef {
        path: handoff.path,
        sha: HandoffSha::new(handoff.sha),
    }
}

fn stored_action(action: &ActionTaken) -> StoredAction {
    match action {
        ActionTaken::Continue => StoredAction::Continue {},
        ActionTaken::Rerun { from_start } => StoredAction::Rerun {
            from_start: *from_start,
        },
        ActionTaken::GoToStep { step } => StoredAction::GoToStep { step: step.clone() },
        ActionTaken::FollowUp { driver } => StoredAction::FollowUp {
            driver: match driver {
                DriverKind::Workflow(workflow) => StoredDriverKind::Workflow {
                    workflow: workflow.clone(),
                },
                DriverKind::Session => StoredDriverKind::Session {},
            },
        },
        ActionTaken::Close {
            resolution,
            cleanup,
        } => StoredAction::Close {
            resolution: (*resolution).into(),
            cleanup: (*cleanup).into(),
        },
    }
}

fn action(action: StoredAction) -> ActionTaken {
    match action {
        StoredAction::Continue {} => ActionTaken::Continue,
        StoredAction::Rerun { from_start } => ActionTaken::Rerun { from_start },
        StoredAction::GoToStep { step } => ActionTaken::GoToStep { step },
        StoredAction::FollowUp { driver } => ActionTaken::FollowUp {
            driver: match driver {
                StoredDriverKind::Workflow { workflow } => DriverKind::Workflow(workflow),
                StoredDriverKind::Session {} => DriverKind::Session,
            },
        },
        StoredAction::Close {
            resolution,
            cleanup,
        } => ActionTaken::Close {
            resolution: resolution.into(),
            cleanup: cleanup.into(),
        },
    }
}

fn stored_via(via: Via) -> StoredVia {
    match via {
        Via::App => StoredVia::App,
        Via::Cli => StoredVia::Cli,
        Via::Mcp => StoredVia::Mcp,
        Via::Terminal => StoredVia::Terminal,
        Via::Harness => StoredVia::Harness,
    }
}

fn via(via: StoredVia) -> Via {
    match via {
        StoredVia::App => Via::App,
        StoredVia::Cli => Via::Cli,
        StoredVia::Mcp => Via::Mcp,
        StoredVia::Terminal => Via::Terminal,
        StoredVia::Harness => Via::Harness,
    }
}

fn stored_spawned_by(by: SpawnedBy) -> StoredSpawnedBy {
    match by {
        SpawnedBy::Graph => StoredSpawnedBy::Graph {},
        SpawnedBy::Answer { ask } => StoredSpawnedBy::Answer { ask },
    }
}

fn spawned_by(by: StoredSpawnedBy) -> SpawnedBy {
    match by {
        StoredSpawnedBy::Graph {} => SpawnedBy::Graph,
        StoredSpawnedBy::Answer { ask } => SpawnedBy::Answer { ask },
    }
}

fn stored_why(why: &Why) -> StoredWhy {
    match why {
        Why::Ended(outcome) => StoredWhy::Ended {
            outcome: outcome.clone(),
        },
        Why::Cap => StoredWhy::Cap {},
        Why::Exited => StoredWhy::Exited {},
        Why::Limit { resets_at } => StoredWhy::Limit {
            resets_at: *resets_at,
        },
        Why::NoReport => StoredWhy::NoReport {},
        Why::Reopened => StoredWhy::Reopened {},
        Why::Failed(want) => StoredWhy::Failed {
            want: (*want).into(),
        },
    }
}

fn why(why: StoredWhy) -> Why {
    match why {
        StoredWhy::Ended { outcome } => Why::Ended(outcome),
        StoredWhy::Cap {} => Why::Cap,
        StoredWhy::Exited {} => Why::Exited,
        StoredWhy::Limit { resets_at } => Why::Limit { resets_at },
        StoredWhy::NoReport {} => Why::NoReport,
        StoredWhy::Reopened {} => Why::Reopened,
        StoredWhy::Failed { want } => Why::Failed(want.into()),
    }
}

impl From<&PatchEvent> for StoredEvent {
    fn from(event: &PatchEvent) -> Self {
        match event {
            PatchEvent::PatchOpened {
                patch,
                name,
                brief,
                workdir,
                branch,
                autonomy,
                by,
                parent,
                at,
            } => Self::PatchOpened {
                patch: *patch,
                name: Some(name.clone()),
                brief: brief.clone(),
                workdir: match workdir {
                    WorkdirSpec::Worktree { repo, path } => StoredWorkdir::Worktree {
                        repo: repo.clone(),
                        path: path.clone(),
                    },
                    WorkdirSpec::ReusedBranch { repo, path } => StoredWorkdir::ReusedBranch {
                        repo: repo.clone(),
                        path: path.clone(),
                    },
                },
                branch: branch.clone(),
                autonomy: *autonomy,
                by: (*by).into(),
                parent: *parent,
                at: *at,
            },
            PatchEvent::PhaseStarted {
                phase,
                driver,
                origin,
                input,
                at,
            } => Self::PhaseStarted {
                phase: phase.as_non_zero(),
                workflow: driver
                    .workflow()
                    .map(|workflow| workflow.workflow().to_json()),
                workflow_fingerprint: driver
                    .workflow()
                    .map(|workflow| workflow.workflow().fingerprint()),
                driver: match driver {
                    Driver::Workflow(_) => StoredDriver::Workflow {},
                    Driver::Session {
                        harness,
                        model,
                        effort,
                    } => StoredDriver::Session {
                        harness: harness.clone(),
                        model: model.clone(),
                        effort: *effort,
                    },
                },
                origin: match origin {
                    Origin::Brief => StoredOrigin::Brief {},
                    Origin::Handoff { run } => StoredOrigin::Handoff {
                        run: stored_key(run),
                    },
                },
                input: input.clone(),
                at: *at,
            },
            PatchEvent::WorkdirReady {
                path,
                branch,
                base,
                at,
            } => Self::WorkdirReady {
                path: path.clone(),
                branch: branch.clone(),
                base: stored_sha(base),
                at: *at,
            },
            PatchEvent::EffectFailed { want, error, at } => Self::EffectFailed {
                want: (*want).into(),
                error: error.clone(),
                at: *at,
            },
            PatchEvent::RunSpawned {
                key,
                parent,
                by,
                seq,
                note,
                session,
                at,
            } => Self::RunSpawned {
                key: stored_key(key),
                parent: parent.as_ref().map(stored_key),
                by: stored_spawned_by(*by),
                seq: *seq,
                note: note.clone(),
                session: session.clone(),
                at: *at,
            },
            PatchEvent::TerminalStarted {
                key,
                terminal,
                restore_point,
                at,
            } => Self::TerminalStarted {
                key: stored_key(key),
                terminal: *terminal,
                restore_point: stored_sha(restore_point),
                at: *at,
            },
            PatchEvent::RunDone {
                key,
                outcome,
                handoff,
                restore_point,
                at,
            } => Self::RunDone {
                key: stored_key(key),
                outcome: outcome.clone(),
                handoff: handoff.as_ref().map(stored_handoff),
                restore_point: stored_sha(restore_point),
                at: *at,
            },
            PatchEvent::OutcomeReported { key, outcome, at } => Self::OutcomeReported {
                key: stored_key(key),
                outcome: outcome.clone(),
                at: *at,
            },
            PatchEvent::StopBlocked { key, reason, at } => Self::StopBlocked {
                key: stored_key(key),
                reason: reason.clone(),
                at: *at,
            },
            PatchEvent::HandoffWritten { key, path, sha, at } => Self::HandoffWritten {
                key: stored_key(key),
                path: path.clone(),
                sha: sha.as_str().to_string(),
                at: *at,
            },
            PatchEvent::EdgeTaken {
                from,
                edge,
                outcome,
                at,
            } => Self::EdgeTaken {
                from: stored_key(from),
                edge: *edge,
                outcome: outcome.clone(),
                at: *at,
            },
            PatchEvent::AskOpened {
                ask,
                kind,
                run,
                why,
                text,
                choices,
                at,
            } => Self::AskOpened {
                ask: *ask,
                kind: *kind,
                run: run.as_ref().map(stored_key),
                why: why.as_ref().map(stored_why),
                text: text.clone(),
                choices: choices.clone(),
                at: *at,
            },
            PatchEvent::Answered {
                ask,
                choice,
                text,
                action,
                review,
                by,
                via,
                at,
            } => Self::Answered {
                ask: *ask,
                choice: choice.clone(),
                text: text.clone(),
                action: action.as_ref().map(stored_action),
                review: review.map(StoredReview::from),
                by: (*by).into(),
                via: stored_via(*via),
                at: *at,
            },
            PatchEvent::SessionBound {
                of,
                session,
                harness,
                version,
                cwd,
                at,
            } => Self::SessionBound {
                key: match of {
                    SessionOf::Run(key) => Some(stored_key(key)),
                    SessionOf::Conductor(_) => None,
                },
                terminal: match of {
                    SessionOf::Run(_) => None,
                    SessionOf::Conductor(terminal) => Some(*terminal),
                },
                session: session.clone(),
                harness: harness.clone(),
                version: version.clone(),
                cwd: cwd.clone(),
                at: *at,
            },
            PatchEvent::Interrupted { key, by, at } => Self::Interrupted {
                key: stored_key(key),
                by: (*by).into(),
                at: *at,
            },
            PatchEvent::RunExited {
                key,
                exit,
                restore_point,
                at,
            } => Self::RunExited {
                key: stored_key(key),
                exit: *exit,
                restore_point: stored_sha(restore_point),
                at: *at,
            },
            PatchEvent::RunContinued { key, text, by, at } => Self::RunContinued {
                key: stored_key(key),
                text: text.clone(),
                by: (*by).into(),
                at: *at,
            },
            PatchEvent::PhaseEnded { phase, answer, at } => Self::PhaseEnded {
                phase: phase.as_non_zero(),
                answer: *answer,
                at: *at,
            },
            PatchEvent::PatchClosed {
                resolution,
                cleanup,
                by,
                reason,
                at,
            } => Self::PatchClosed {
                resolution: (*resolution).into(),
                cleanup: (*cleanup).into(),
                by: (*by).into(),
                reason: (*reason).into(),
                at: *at,
            },
            PatchEvent::PatchReopened { phase, by, at } => Self::PatchReopened {
                phase: phase.as_non_zero(),
                by: (*by).into(),
                at: *at,
            },
            PatchEvent::PatchTitled { title, by, at } => Self::PatchTitled {
                title: title.clone(),
                by: (*by).into(),
                at: *at,
            },
            PatchEvent::PatchPaused { by, at } => Self::PatchPaused {
                by: (*by).into(),
                at: *at,
            },
            PatchEvent::PatchResumed { by, at } => Self::PatchResumed {
                by: (*by).into(),
                at: *at,
            },
            PatchEvent::WorkdirRemoved { at } => Self::WorkdirRemoved { at: *at },
            PatchEvent::ReviewRequested {
                key,
                outcome,
                handoff,
                restore_point,
                scope,
                at,
            } => Self::ReviewRequested {
                key: stored_key(key),
                outcome: outcome.clone(),
                handoff: handoff.as_ref().map(stored_handoff),
                restore_point: stored_sha(restore_point),
                scope: *scope,
                at: *at,
            },
            PatchEvent::TerminalOpened {
                terminal,
                kind,
                session,
                at,
            } => Self::TerminalOpened {
                terminal: *terminal,
                kind: (*kind).into(),
                session: session.clone(),
                at: *at,
            },
            PatchEvent::TerminalClosed { terminal, at } => Self::TerminalClosed {
                terminal: *terminal,
                at: *at,
            },
        }
    }
}

impl StoredEvent {
    /// The event, with PhaseStarted's workflow read and checked.
    fn into_event(self) -> Result<PatchEvent, EventReadError> {
        let event = match self {
            Self::PatchOpened {
                patch,
                name,
                brief,
                workdir,
                branch,
                autonomy,
                by,
                parent,
                at,
            } => PatchEvent::PatchOpened {
                name: match name {
                    Some(name) => name,
                    None => name_from_branch(&branch, patch)?,
                },
                patch,
                brief,
                workdir: match workdir {
                    StoredWorkdir::Worktree { repo, path } => WorkdirSpec::Worktree { repo, path },
                    StoredWorkdir::ReusedBranch { repo, path } => {
                        WorkdirSpec::ReusedBranch { repo, path }
                    }
                },
                branch,
                autonomy,
                by: by.into(),
                parent,
                at,
            },
            Self::PhaseStarted {
                phase,
                driver,
                workflow,
                workflow_fingerprint,
                origin,
                input,
                at,
            } => PatchEvent::PhaseStarted {
                phase: PhaseNumber::new(phase),
                driver: match driver {
                    StoredDriver::Workflow {} => {
                        let (Some(workflow), Some(fingerprint)) = (workflow, workflow_fingerprint)
                        else {
                            return Err(EventReadError::Malformed {
                                event_type: Some("PhaseStarted".to_string()),
                                message: "workflow: a workflow phase has none".to_string(),
                            });
                        };
                        Driver::Workflow(Box::new(read_workflow(workflow, &fingerprint)?))
                    }
                    StoredDriver::Session {
                        harness,
                        model,
                        effort,
                    } => {
                        if workflow.is_some() || workflow_fingerprint.is_some() {
                            return Err(EventReadError::Malformed {
                                event_type: Some("PhaseStarted".to_string()),
                                message: "workflow: a session phase has none".to_string(),
                            });
                        }
                        Driver::Session {
                            harness,
                            model,
                            effort,
                        }
                    }
                },
                origin: match origin {
                    StoredOrigin::Brief {} => Origin::Brief,
                    StoredOrigin::Handoff { run } => Origin::Handoff { run: run.0 },
                },
                input,
                at,
            },
            Self::WorkdirReady {
                path,
                branch,
                base,
                at,
            } => PatchEvent::WorkdirReady {
                path,
                branch,
                base: commit_sha(base),
                at,
            },
            Self::EffectFailed { want, error, at } => PatchEvent::EffectFailed {
                want: want.into(),
                error,
                at,
            },
            Self::RunSpawned {
                key,
                parent,
                by,
                seq,
                note,
                session,
                at,
            } => PatchEvent::RunSpawned {
                key: key.0,
                parent: parent.map(|parent| parent.0),
                by: spawned_by(by),
                seq,
                note,
                session,
                at,
            },
            Self::TerminalStarted {
                key,
                terminal,
                restore_point,
                at,
            } => PatchEvent::TerminalStarted {
                key: key.0,
                terminal,
                restore_point: commit_sha(restore_point),
                at,
            },
            Self::SessionBound {
                key,
                terminal,
                session,
                harness,
                version,
                cwd,
                at,
            } => PatchEvent::SessionBound {
                of: match (key, terminal) {
                    (Some(key), None) => SessionOf::Run(key.0),
                    (None, Some(terminal)) => SessionOf::Conductor(terminal),
                    _ => {
                        return Err(malformed(
                            Some("SessionBound".to_string()),
                            "exactly one of `key` and `terminal`",
                        ));
                    }
                },
                session,
                harness,
                version,
                cwd,
                at,
            },
            Self::Interrupted { key, by, at } => PatchEvent::Interrupted {
                key: key.0,
                by: by.into(),
                at,
            },
            Self::RunExited {
                key,
                exit,
                restore_point,
                at,
            } => PatchEvent::RunExited {
                key: key.0,
                exit,
                restore_point: commit_sha(restore_point),
                at,
            },
            Self::RunContinued { key, text, by, at } => PatchEvent::RunContinued {
                key: key.0,
                text,
                by: by.into(),
                at,
            },
            Self::RunDone {
                key,
                outcome,
                handoff,
                restore_point,
                at,
            } => PatchEvent::RunDone {
                key: key.0,
                outcome,
                handoff: handoff.map(self::handoff),
                restore_point: commit_sha(restore_point),
                at,
            },
            Self::OutcomeReported { key, outcome, at } => PatchEvent::OutcomeReported {
                key: key.0,
                outcome,
                at,
            },
            Self::StopBlocked { key, reason, at } => PatchEvent::StopBlocked {
                key: key.0,
                reason,
                at,
            },
            Self::HandoffWritten { key, path, sha, at } => PatchEvent::HandoffWritten {
                key: key.0,
                path,
                sha: HandoffSha::new(sha),
                at,
            },
            Self::EdgeTaken {
                from,
                edge,
                outcome,
                at,
            } => PatchEvent::EdgeTaken {
                from: from.0,
                edge,
                outcome,
                at,
            },
            Self::AskOpened {
                ask,
                kind,
                run,
                why,
                text,
                choices,
                at,
            } => PatchEvent::AskOpened {
                ask,
                kind,
                run: run.map(|run| run.0),
                why: why.map(self::why),
                text,
                choices,
                at,
            },
            Self::Answered {
                ask,
                choice,
                text,
                action,
                review,
                by,
                via,
                at,
            } => PatchEvent::Answered {
                ask,
                choice,
                text,
                action: action.map(self::action),
                review: review.map(ReviewAnswer::from),
                by: by.into(),
                via: self::via(via),
                at,
            },
            Self::PhaseEnded { phase, answer, at } => PatchEvent::PhaseEnded {
                phase: PhaseNumber::new(phase),
                answer,
                at,
            },
            Self::PatchClosed {
                resolution,
                cleanup,
                by,
                reason,
                at,
            } => PatchEvent::PatchClosed {
                resolution: resolution.into(),
                cleanup: cleanup.into(),
                by: by.into(),
                reason: reason.into(),
                at,
            },
            Self::PatchReopened { phase, by, at } => PatchEvent::PatchReopened {
                phase: PhaseNumber::new(phase),
                by: by.into(),
                at,
            },
            Self::PatchTitled { title, by, at } => PatchEvent::PatchTitled {
                title,
                by: by.into(),
                at,
            },
            Self::PatchPaused { by, at } => PatchEvent::PatchPaused { by: by.into(), at },
            Self::PatchResumed { by, at } => PatchEvent::PatchResumed { by: by.into(), at },
            Self::WorkdirRemoved { at } => PatchEvent::WorkdirRemoved { at },
            Self::ReviewRequested {
                key,
                outcome,
                handoff,
                restore_point,
                scope,
                at,
            } => PatchEvent::ReviewRequested {
                key: key.0,
                outcome,
                handoff: handoff.map(self::handoff),
                restore_point: commit_sha(restore_point),
                scope,
                at,
            },
            Self::TerminalOpened {
                terminal,
                kind,
                session,
                at,
            } => PatchEvent::TerminalOpened {
                terminal,
                kind: kind.into(),
                session,
                at,
            },
            Self::TerminalClosed { terminal, at } => PatchEvent::TerminalClosed { terminal, at },
        };
        Ok(event)
    }
}

/// Reads PhaseStarted's stored workflow; it must still validate and still
/// have the fingerprint stored beside it.
fn read_workflow(
    workflow: Value,
    stored: &WorkflowFingerprint,
) -> Result<ValidWorkflow, EventReadError> {
    let workflow = Workflow::from_json(workflow).map_err(|error| {
        let message = match error {
            WorkflowError::Shape { path, message } if !path.is_empty() => {
                format!("`workflow.{path}`: {message}")
            }
            other => format!("`workflow`: {other}"),
        };
        malformed(Some("PhaseStarted".to_string()), &message)
    })?;
    let workflow = workflow
        .validate()
        .map_err(EventReadError::InvalidWorkflow)?;
    let computed = workflow.workflow().fingerprint();
    if &computed != stored {
        return Err(EventReadError::FingerprintMismatch {
            stored: stored.clone(),
            computed,
        });
    }
    Ok(workflow)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A `StoredEvent` variant missing from `TYPES` would read as
    /// `UnknownType`; serde's "expected one of" lists the variants.
    #[test]
    fn types_lists_every_stored_event() {
        let error = match serde_json::from_value::<StoredEvent>(json!({"NoSuchEvent": {}})) {
            Ok(_) => panic!("read a variant that doesn't exist"),
            Err(error) => error.to_string(),
        };
        let Some((_, expected)) = error.split_once("expected one of ") else {
            panic!("serde didn't list the variants: {error}");
        };
        let variants: Vec<&str> = expected
            .split(", ")
            .map(|variant| variant.trim_matches('`'))
            .collect();

        assert_eq!(variants, TYPES);
    }

    #[test]
    fn stored_types_list_the_v4_run_events() {
        let key = RunKey::graph(
            PhaseNumber::FIRST,
            crate::StepId::new("impl").unwrap(),
            crate::RunNumber::FIRST,
        );
        let at = Timestamp::from_second(1_800_000_000).unwrap();
        let events = [
            (
                "Interrupted",
                PatchEvent::Interrupted {
                    key: key.clone(),
                    by: By::Person,
                    at,
                },
            ),
            (
                "RunExited",
                PatchEvent::RunExited {
                    key: key.clone(),
                    exit: Some(143),
                    restore_point: Some(CommitSha::new("a".repeat(40))),
                    at,
                },
            ),
            (
                "RunContinued",
                PatchEvent::RunContinued {
                    key,
                    text: Some("Use the cache".to_string()),
                    by: By::Patchbay,
                    at,
                },
            ),
        ];

        for (event_type, event) in events {
            let json = event.to_json();

            assert!(TYPES.contains(&event_type), "{event_type} not in TYPES");
            assert_eq!(json["type"], event_type);
            assert_eq!(json["v"], 1);
            assert_eq!(PatchEvent::from_json(json), Ok(event));
        }
        for retired in ["StopRequested", "RunStopped", "RunResumed"] {
            assert!(!TYPES.contains(&retired), "{retired} still in TYPES");
        }
    }

    #[test]
    fn handoff_gate_events_round_trip() {
        let key = RunKey::graph(
            PhaseNumber::FIRST,
            crate::StepId::new("triage").unwrap(),
            crate::RunNumber::FIRST,
        );
        let at = Timestamp::from_second(1_800_000_000).unwrap();
        let path = PathBuf::from("/worktrees/rate-limit/.patchbay/handoffs/01-triage-r1.md");
        let sha = HandoffSha::new("5d41402abc4b2a76b9719d911017c592");
        let small = Outcome::Custom(crate::CustomOutcome::new("small").unwrap());
        let events = [
            (
                "OutcomeReported",
                PatchEvent::OutcomeReported {
                    key: key.clone(),
                    outcome: small.clone(),
                    at,
                },
            ),
            (
                "StopBlocked",
                PatchEvent::StopBlocked {
                    key: key.clone(),
                    reason: "report one of: small, big".to_string(),
                    at,
                },
            ),
            (
                "HandoffWritten",
                PatchEvent::HandoffWritten {
                    key: key.clone(),
                    path: path.clone(),
                    sha: sha.clone(),
                    at,
                },
            ),
            (
                "RunDone",
                PatchEvent::RunDone {
                    key,
                    outcome: Some(small),
                    handoff: Some(HandoffRef { path, sha }),
                    restore_point: None,
                    at,
                },
            ),
        ];

        for (event_type, event) in events {
            let json = event.to_json();

            assert!(TYPES.contains(&event_type), "{event_type} not in TYPES");
            assert_eq!(json["type"], event_type);
            assert_eq!(json["v"], 1);
            assert_eq!(PatchEvent::from_json(json), Ok(event));
        }
    }

    fn review_key() -> RunKey {
        "p1/impl#1".parse().unwrap()
    }

    fn answered_with(review: Option<ReviewAnswer>) -> PatchEvent {
        PatchEvent::Answered {
            ask: Some(AskId::from_uuid(uuid::Uuid::from_u128(2))),
            choice: None,
            text: Some("rename X".to_string()),
            action: None,
            review,
            by: By::Person,
            via: Via::App,
            at: Timestamp::from_second(1_800_000_000).unwrap(),
        }
    }

    #[test]
    fn review_events_round_trip() {
        let at = Timestamp::from_second(1_800_000_000).unwrap();
        let events = [
            PatchEvent::ReviewRequested {
                key: review_key(),
                outcome: Outcome::Fail,
                handoff: Some(HandoffRef {
                    path: PathBuf::from("/w/.patchbay/handoffs/01-impl-r1.md"),
                    sha: HandoffSha::new("abc"),
                }),
                restore_point: Some(CommitSha::new("a".repeat(40))),
                scope: ReviewScope::Phase,
                at,
            },
            PatchEvent::ReviewRequested {
                key: review_key(),
                outcome: Outcome::Success,
                handoff: None,
                restore_point: None,
                scope: ReviewScope::Run,
                at,
            },
            answered_with(Some(ReviewAnswer::Approve)),
            answered_with(Some(ReviewAnswer::Changes { fresh: false })),
            answered_with(Some(ReviewAnswer::Changes { fresh: true })),
        ];

        for event in events {
            let json = event.to_json();

            assert_eq!(json["v"], 1);
            assert_eq!(PatchEvent::from_json(json), Ok(event));
        }
        assert!(TYPES.contains(&"ReviewRequested"));
    }

    #[test]
    fn answered_without_review_still_reads() {
        let mut json = answered_with(None).to_json();
        if let Value::Object(fields) = &mut json {
            fields.remove("review");
        }

        assert_eq!(PatchEvent::from_json(json), Ok(answered_with(None)));
    }

    #[test]
    fn patch_opened_round_trips_the_worktrees_repo_and_planned_path() {
        let opened = PatchEvent::PatchOpened {
            name: crate::PatchName::new("rate-limit").unwrap(),
            patch: PatchId::from_uuid(uuid::Uuid::from_u128(1)),
            brief: Brief::new("x"),
            workdir: WorkdirSpec::Worktree {
                repo: PathBuf::from("/repo"),
                path: PathBuf::from("/worktrees/x"),
            },
            branch: Branch::new("pb/x"),
            autonomy: Autonomy::Manual,
            by: crate::By::Person,
            parent: None,
            at: Timestamp::from_second(1_800_000_000).unwrap(),
        };

        let json = opened.to_json();

        assert_eq!(
            json["workdir"],
            json!({"kind": "worktree", "repo": "/repo", "path": "/worktrees/x"})
        );
        assert_eq!(PatchEvent::from_json(json), Ok(opened));
    }

    fn opened_on(branch: &str) -> PatchEvent {
        PatchEvent::PatchOpened {
            name: crate::PatchName::new("rate-limit").unwrap(),
            patch: PatchId::from_uuid(uuid::Uuid::from_u128(1)),
            brief: Brief::new("x"),
            workdir: WorkdirSpec::Worktree {
                repo: PathBuf::from("/repo"),
                path: PathBuf::from("/worktrees/x"),
            },
            branch: Branch::new(branch),
            autonomy: Autonomy::Manual,
            by: crate::By::Person,
            parent: None,
            at: Timestamp::from_second(1_800_000_000).unwrap(),
        }
    }

    fn name_of(event: &PatchEvent) -> String {
        match event {
            PatchEvent::PatchOpened { name, .. } => name.to_string(),
            other => panic!("not PatchOpened: {other:?}"),
        }
    }

    fn without_name(event: &PatchEvent) -> Value {
        let mut json = event.to_json();
        if let Value::Object(fields) = &mut json {
            fields.remove("name");
        }
        json
    }

    #[test]
    fn patch_opened_round_trips_its_name() {
        let opened = opened_on("pb/some-branch");

        let json = opened.to_json();

        assert_eq!(json["name"], "rate-limit");
        assert_eq!(PatchEvent::from_json(json), Ok(opened));
    }

    #[test]
    fn patch_opened_without_a_name_reads_it_from_the_branch() {
        let read = PatchEvent::from_json(without_name(&opened_on("pb/rate-limit"))).unwrap();
        let odd = PatchEvent::from_json(without_name(&opened_on("feature/X y"))).unwrap();

        assert_eq!(name_of(&read), "rate-limit");
        assert_eq!(name_of(&odd), "00000000-0000-0000-0000-000000000001");
    }

    #[test]
    fn patch_opened_with_an_invalid_name_is_a_read_error() {
        let mut json = opened_on("pb/x").to_json();
        json["name"] = json!("Not Valid");

        assert!(matches!(
            PatchEvent::from_json(json),
            Err(EventReadError::Malformed { .. })
        ));
    }

    #[test]
    fn patch_opened_and_workdir_ready_round_trip_without_env_or_port() {
        let at = Timestamp::from_second(1_800_000_000).unwrap();
        let opened = PatchEvent::PatchOpened {
            name: crate::PatchName::new("rate-limit").unwrap(),
            patch: PatchId::from_uuid(uuid::Uuid::from_u128(1)),
            brief: Brief::new("Rate-limit the API"),
            workdir: WorkdirSpec::Worktree {
                repo: PathBuf::from("/repo"),
                path: PathBuf::from("/worktrees/rate-limit"),
            },
            branch: Branch::new("pb/rate-limit"),
            autonomy: Autonomy::Manual,
            by: crate::By::Person,
            parent: None,
            at,
        };
        let ready = PatchEvent::WorkdirReady {
            path: PathBuf::from("/worktrees/rate-limit"),
            branch: Branch::new("pb/rate-limit"),
            base: None,
            at,
        };
        let events = [
            opened.clone(),
            ready.clone(),
            PatchEvent::EffectFailed {
                want: WantKind::Workdir,
                error: "branch already checked out".to_string(),
                at,
            },
            PatchEvent::AskOpened {
                ask: AskId::from_uuid(uuid::Uuid::from_u128(2)),
                kind: AskKind::Next,
                run: None,
                why: Some(Why::Failed(WantKind::Workdir)),
                text: "the workdir couldn't be made: branch already checked out".to_string(),
                choices: Vec::new(),
                at,
            },
            PatchEvent::EffectFailed {
                want: WantKind::Restore,
                error: "checkout failed".to_string(),
                at,
            },
            PatchEvent::AskOpened {
                ask: AskId::from_uuid(uuid::Uuid::from_u128(3)),
                kind: AskKind::Next,
                run: Some("p1/impl#2".parse().unwrap()),
                why: Some(Why::Failed(WantKind::Restore)),
                text: "p1/impl#2 didn't start".to_string(),
                choices: Vec::new(),
                at,
            },
        ];

        for event in events {
            let json = event.to_json();

            assert_eq!(json["v"], 1);
            assert_eq!(PatchEvent::from_json(json), Ok(event));
        }
        assert!(opened.to_json().get("env").is_none());
        assert!(ready.to_json().get("port").is_none());
        assert!(!TYPES.contains(&"SetupDone"));
    }

    #[test]
    fn failed_run_why_round_trips() {
        let at = Timestamp::from_second(1_800_000_000).unwrap();
        let events = [
            PatchEvent::EffectFailed {
                want: WantKind::Run,
                error: "claude not found".to_string(),
                at,
            },
            PatchEvent::AskOpened {
                ask: AskId::from_uuid(uuid::Uuid::from_u128(4)),
                kind: AskKind::Next,
                run: Some("p1/impl#2".parse().unwrap()),
                why: Some(Why::Failed(WantKind::Run)),
                text: "p1/impl#2 didn't start: claude not found".to_string(),
                choices: Vec::new(),
                at,
            },
        ];

        for event in events {
            let json = event.to_json();

            assert_eq!(PatchEvent::from_json(json), Ok(event));
        }
    }

    #[test]
    fn run_done_stores_its_handoff_as_path_and_sha() {
        let json = PatchEvent::RunDone {
            key: "p1/impl#1".parse().unwrap(),
            outcome: Some(Outcome::Success),
            handoff: Some(HandoffRef {
                path: PathBuf::from("/w/.patchbay/handoffs/01-impl-r1.md"),
                sha: HandoffSha::new("abc"),
            }),
            restore_point: None,
            at: Timestamp::from_second(1_800_000_000).unwrap(),
        }
        .to_json();

        assert_eq!(
            json["handoff"],
            json!({"path": "/w/.patchbay/handoffs/01-impl-r1.md", "sha": "abc"})
        );
    }
}
