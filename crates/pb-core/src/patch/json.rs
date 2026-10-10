//! Patch events as stored JSON (D8, D25): `{"type", "v", ...fields}`, one
//! object per line of a patch's log.

use std::num::NonZeroU32;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use super::{
    AnswerOption, Branch, Brief, By, Cleanup, Driver, NoteSource, Origin, PatchEvent, Prefill,
    Resolution, SpawnedBy, StopCause, WantKind, Why, WorkdirSpec,
};
use crate::{
    AskId, AskKind, Autonomy, CommitSha, Diagnostic, EdgeId, HarnessId, Outcome, ParseError,
    PatchId, RunKey, SessionId, SweepNumber, TerminalId, ValidWorkflow, Workflow, WorkflowError,
    WorkflowFingerprint,
};

/// The `v` every patch event is written with and the only one read (D25);
/// older ones go through pb-store's upcasters first.
const VERSION: u64 = 1;

/// Every patch event `type`, so an unknown one is told apart from a
/// malformed known one before `v` is checked.
const TYPES: [&str; 12] = [
    "PatchOpened",
    "SweepStarted",
    "WorkdirReady",
    "RunSpawned",
    "TerminalStarted",
    "SessionBound",
    "StopRequested",
    "RunStopped",
    "RunResumed",
    "RunDone",
    "EdgeTaken",
    "AskOpened",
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
    /// SweepStarted's workflow no longer validates.
    #[error("the sweep's workflow doesn't validate: {}", messages(.0))]
    InvalidWorkflow(Vec<Diagnostic>),
    /// SweepStarted's stored fingerprint isn't its workflow's.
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

    /// Reads a stored event (`v` must be 1); re-validates SweepStarted's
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
        brief: Brief,
        workdir: StoredWorkdir,
        branch: Branch,
        autonomy: Autonomy,
        at: Timestamp,
    },
    SweepStarted {
        sweep: NonZeroU32,
        driver: StoredDriver,
        /// The `Workflow` in full, re-validated on read.
        workflow: Value,
        workflow_fingerprint: WorkflowFingerprint,
        origin: StoredOrigin,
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
        key: StoredKey,
        session: SessionId,
        harness: HarnessId,
        version: String,
        cwd: PathBuf,
        at: Timestamp,
    },
    StopRequested {
        key: StoredKey,
        by: StoredBy,
        at: Timestamp,
    },
    RunStopped {
        key: StoredKey,
        cause: StoredStopCause,
        #[serde(deserialize_with = "Option::deserialize")]
        restore_point: Option<String>,
        at: Timestamp,
    },
    RunResumed {
        key: StoredKey,
        #[serde(deserialize_with = "Option::deserialize")]
        prompt: Option<String>,
        by: StoredBy,
        at: Timestamp,
    },
    RunDone {
        key: StoredKey,
        #[serde(deserialize_with = "Option::deserialize")]
        outcome: Option<Outcome>,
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
        key: Option<StoredKey>,
        #[serde(deserialize_with = "Option::deserialize")]
        why: Option<StoredWhy>,
        options: Vec<StoredAnswerOption>,
        #[serde(deserialize_with = "Option::deserialize")]
        suggested: Option<StoredAnswerOption>,
        #[serde(deserialize_with = "Option::deserialize")]
        prefill: Option<StoredPrefill>,
        text: String,
        at: Timestamp,
    },
}

/// A run key as its path string, `s1/research#1/reader.2#1`.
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

// The enum fields are objects tagged by `kind`, so a variant can gain fields
// later without a new `v`.

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredWorkdir {
    Worktree {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredDriver {
    Graph {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredOrigin {
    Brief {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredSpawnedBy {
    Graph {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredWhy {
    Ended { outcome: Outcome },
    Cap {},
    Stopped { cause: StoredStopCause },
    Changes {},
    HandedOff {},
    Failed { want: StoredWantKind },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredBy {
    Person {},
    Patchbay {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredStopCause {
    Person {},
    Limit { resets_at: Timestamp },
    Lost {},
    HandoffInvalid {},
    Stuck {},
    Refusal {},
    Deadlock {},
}

impl From<By> for StoredBy {
    fn from(by: By) -> Self {
        match by {
            By::Person => Self::Person {},
            By::Patchbay => Self::Patchbay {},
        }
    }
}

impl From<StoredBy> for By {
    fn from(by: StoredBy) -> Self {
        match by {
            StoredBy::Person {} => Self::Person,
            StoredBy::Patchbay {} => Self::Patchbay,
        }
    }
}

impl From<StopCause> for StoredStopCause {
    fn from(cause: StopCause) -> Self {
        match cause {
            StopCause::Person => Self::Person {},
            StopCause::Limit { resets_at } => Self::Limit { resets_at },
            StopCause::Lost => Self::Lost {},
            StopCause::HandoffInvalid => Self::HandoffInvalid {},
            StopCause::Stuck => Self::Stuck {},
            StopCause::Refusal => Self::Refusal {},
            StopCause::Deadlock => Self::Deadlock {},
        }
    }
}

impl From<StoredStopCause> for StopCause {
    fn from(cause: StoredStopCause) -> Self {
        match cause {
            StoredStopCause::Person {} => Self::Person,
            StoredStopCause::Limit { resets_at } => Self::Limit { resets_at },
            StoredStopCause::Lost {} => Self::Lost,
            StoredStopCause::HandoffInvalid {} => Self::HandoffInvalid,
            StoredStopCause::Stuck {} => Self::Stuck,
            StoredStopCause::Refusal {} => Self::Refusal,
            StoredStopCause::Deadlock {} => Self::Deadlock,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredAnswerOption {
    Resume {},
    Retry {},
    SetOutcome {},
    FollowUp {},
    Close {},
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum StoredPrefill {
    Prompt {
        text: String,
    },
    Note {
        from: StoredNoteSource,
        key: StoredKey,
    },
    Instruct {
        #[serde(deserialize_with = "Option::deserialize")]
        input: Option<String>,
    },
    Close {
        resolution: StoredResolution,
        cleanup: StoredCleanup,
    },
}

// Closed sets of names, never to carry fields: plain strings.

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredWantKind {
    Workdir,
    Run,
    Stop,
    Ask,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredNoteSource {
    KnownGaps,
    ReviewComments,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredResolution {
    Done,
    Dropped,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredCleanup {
    Keep,
    Delete,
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

fn stored_option(option: &AnswerOption) -> StoredAnswerOption {
    match option {
        AnswerOption::Resume => StoredAnswerOption::Resume {},
        AnswerOption::Retry => StoredAnswerOption::Retry {},
        AnswerOption::SetOutcome => StoredAnswerOption::SetOutcome {},
        AnswerOption::FollowUp => StoredAnswerOption::FollowUp {},
        AnswerOption::Close => StoredAnswerOption::Close {},
    }
}

fn answer_option(option: StoredAnswerOption) -> AnswerOption {
    match option {
        StoredAnswerOption::Resume {} => AnswerOption::Resume,
        StoredAnswerOption::Retry {} => AnswerOption::Retry,
        StoredAnswerOption::SetOutcome {} => AnswerOption::SetOutcome,
        StoredAnswerOption::FollowUp {} => AnswerOption::FollowUp,
        StoredAnswerOption::Close {} => AnswerOption::Close,
    }
}

fn stored_why(why: &Why) -> StoredWhy {
    match why {
        Why::Ended(outcome) => StoredWhy::Ended {
            outcome: outcome.clone(),
        },
        Why::Cap => StoredWhy::Cap {},
        Why::Stopped(cause) => StoredWhy::Stopped {
            cause: (*cause).into(),
        },
        Why::Exited => todo!("#166"),
        Why::Changes => StoredWhy::Changes {},
        Why::HandedOff => StoredWhy::HandedOff {},
        Why::Failed(want) => StoredWhy::Failed {
            want: match want {
                WantKind::Workdir => StoredWantKind::Workdir,
                WantKind::Run => StoredWantKind::Run,
                WantKind::Stop => StoredWantKind::Stop,
                WantKind::Ask => StoredWantKind::Ask,
            },
        },
    }
}

fn why(why: StoredWhy) -> Why {
    match why {
        StoredWhy::Ended { outcome } => Why::Ended(outcome),
        StoredWhy::Cap {} => Why::Cap,
        StoredWhy::Stopped { cause } => Why::Stopped(cause.into()),
        StoredWhy::Changes {} => Why::Changes,
        StoredWhy::HandedOff {} => Why::HandedOff,
        StoredWhy::Failed { want } => Why::Failed(match want {
            StoredWantKind::Workdir => WantKind::Workdir,
            StoredWantKind::Run => WantKind::Run,
            StoredWantKind::Stop => WantKind::Stop,
            StoredWantKind::Ask => WantKind::Ask,
        }),
    }
}

fn stored_prefill(prefill: &Prefill) -> StoredPrefill {
    match prefill {
        Prefill::Prompt(text) => StoredPrefill::Prompt { text: text.clone() },
        Prefill::Note { from, key } => StoredPrefill::Note {
            from: match from {
                NoteSource::KnownGaps => StoredNoteSource::KnownGaps,
                NoteSource::ReviewComments => StoredNoteSource::ReviewComments,
            },
            key: stored_key(key),
        },
        Prefill::Instruct { input } => StoredPrefill::Instruct {
            input: input.clone(),
        },
        Prefill::Close {
            resolution,
            cleanup,
        } => StoredPrefill::Close {
            resolution: match resolution {
                Resolution::Done => StoredResolution::Done,
                Resolution::Dropped => StoredResolution::Dropped,
            },
            cleanup: match cleanup {
                Cleanup::Keep => StoredCleanup::Keep,
                Cleanup::Delete => StoredCleanup::Delete,
            },
        },
    }
}

fn prefill(prefill: StoredPrefill) -> Prefill {
    match prefill {
        StoredPrefill::Prompt { text } => Prefill::Prompt(text),
        StoredPrefill::Note { from, key } => Prefill::Note {
            from: match from {
                StoredNoteSource::KnownGaps => NoteSource::KnownGaps,
                StoredNoteSource::ReviewComments => NoteSource::ReviewComments,
            },
            key: key.0,
        },
        StoredPrefill::Instruct { input } => Prefill::Instruct { input },
        StoredPrefill::Close {
            resolution,
            cleanup,
        } => Prefill::Close {
            resolution: match resolution {
                StoredResolution::Done => Resolution::Done,
                StoredResolution::Dropped => Resolution::Dropped,
            },
            cleanup: match cleanup {
                StoredCleanup::Keep => Cleanup::Keep,
                StoredCleanup::Delete => Cleanup::Delete,
            },
        },
    }
}

impl From<&PatchEvent> for StoredEvent {
    fn from(event: &PatchEvent) -> Self {
        match event {
            PatchEvent::PatchOpened {
                patch,
                brief,
                workdir,
                branch,
                autonomy,
                at,
            } => Self::PatchOpened {
                patch: *patch,
                brief: brief.clone(),
                workdir: match workdir {
                    WorkdirSpec::Worktree => StoredWorkdir::Worktree {},
                },
                branch: branch.clone(),
                autonomy: *autonomy,
                at: *at,
            },
            PatchEvent::SweepStarted {
                sweep,
                driver,
                workflow,
                workflow_fingerprint,
                origin,
                at,
            } => Self::SweepStarted {
                sweep: sweep.as_non_zero(),
                driver: match driver {
                    Driver::Graph => StoredDriver::Graph {},
                },
                workflow: workflow.workflow().to_json(),
                workflow_fingerprint: workflow_fingerprint.clone(),
                origin: match origin {
                    Origin::Brief => StoredOrigin::Brief {},
                },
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
            PatchEvent::RunSpawned {
                key,
                parent,
                by,
                seq,
                at,
            } => Self::RunSpawned {
                key: stored_key(key),
                parent: parent.as_ref().map(stored_key),
                by: match by {
                    SpawnedBy::Graph => StoredSpawnedBy::Graph {},
                },
                seq: *seq,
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
                restore_point,
                at,
            } => Self::RunDone {
                key: stored_key(key),
                outcome: outcome.clone(),
                restore_point: stored_sha(restore_point),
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
                key,
                why,
                options,
                suggested,
                prefill,
                text,
                at,
            } => Self::AskOpened {
                ask: *ask,
                kind: *kind,
                key: key.as_ref().map(stored_key),
                why: why.as_ref().map(stored_why),
                options: options.iter().map(stored_option).collect(),
                suggested: suggested.as_ref().map(stored_option),
                prefill: prefill.as_ref().map(stored_prefill),
                text: text.clone(),
                at: *at,
            },
            PatchEvent::SessionBound {
                key,
                session,
                harness,
                version,
                cwd,
                at,
            } => Self::SessionBound {
                key: stored_key(key),
                session: session.clone(),
                harness: harness.clone(),
                version: version.clone(),
                cwd: cwd.clone(),
                at: *at,
            },
            PatchEvent::StopRequested { key, by, at } => Self::StopRequested {
                key: stored_key(key),
                by: (*by).into(),
                at: *at,
            },
            PatchEvent::RunStopped {
                key,
                cause,
                restore_point,
                at,
            } => Self::RunStopped {
                key: stored_key(key),
                cause: (*cause).into(),
                restore_point: stored_sha(restore_point),
                at: *at,
            },
            PatchEvent::RunResumed {
                key,
                prompt,
                by,
                at,
            } => Self::RunResumed {
                key: stored_key(key),
                prompt: prompt.clone(),
                by: (*by).into(),
                at: *at,
            },
            PatchEvent::Interrupted { .. }
            | PatchEvent::RunExited { .. }
            | PatchEvent::RunContinued { .. } => todo!("#166"),
        }
    }
}

impl StoredEvent {
    /// The event, with SweepStarted's workflow read and checked.
    fn into_event(self) -> Result<PatchEvent, EventReadError> {
        let event = match self {
            Self::PatchOpened {
                patch,
                brief,
                workdir,
                branch,
                autonomy,
                at,
            } => PatchEvent::PatchOpened {
                patch,
                brief,
                workdir: match workdir {
                    StoredWorkdir::Worktree {} => WorkdirSpec::Worktree,
                },
                branch,
                autonomy,
                at,
            },
            Self::SweepStarted {
                sweep,
                driver,
                workflow,
                workflow_fingerprint,
                origin,
                at,
            } => PatchEvent::SweepStarted {
                sweep: SweepNumber::new(sweep),
                driver: match driver {
                    StoredDriver::Graph {} => Driver::Graph,
                },
                workflow: Box::new(read_workflow(workflow, &workflow_fingerprint)?),
                workflow_fingerprint,
                origin: match origin {
                    StoredOrigin::Brief {} => Origin::Brief,
                },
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
            Self::RunSpawned {
                key,
                parent,
                by,
                seq,
                at,
            } => PatchEvent::RunSpawned {
                key: key.0,
                parent: parent.map(|parent| parent.0),
                by: match by {
                    StoredSpawnedBy::Graph {} => SpawnedBy::Graph,
                },
                seq,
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
                session,
                harness,
                version,
                cwd,
                at,
            } => PatchEvent::SessionBound {
                key: key.0,
                session,
                harness,
                version,
                cwd,
                at,
            },
            Self::StopRequested { key, by, at } => PatchEvent::StopRequested {
                key: key.0,
                by: by.into(),
                at,
            },
            Self::RunStopped {
                key,
                cause,
                restore_point,
                at,
            } => PatchEvent::RunStopped {
                key: key.0,
                cause: cause.into(),
                restore_point: commit_sha(restore_point),
                at,
            },
            Self::RunResumed {
                key,
                prompt,
                by,
                at,
            } => PatchEvent::RunResumed {
                key: key.0,
                prompt,
                by: by.into(),
                at,
            },
            Self::RunDone {
                key,
                outcome,
                restore_point,
                at,
            } => PatchEvent::RunDone {
                key: key.0,
                outcome,
                restore_point: commit_sha(restore_point),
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
                key,
                why,
                options,
                suggested,
                prefill: stored,
                text,
                at,
            } => PatchEvent::AskOpened {
                ask,
                kind,
                key: key.map(|key| key.0),
                why: why.map(self::why),
                options: options.into_iter().map(answer_option).collect(),
                suggested: suggested.map(answer_option),
                prefill: stored.map(prefill),
                text,
                at,
            },
        };
        Ok(event)
    }
}

/// Reads SweepStarted's stored workflow; it must still validate and still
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
        malformed(Some("SweepStarted".to_string()), &message)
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
            SweepNumber::FIRST,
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
}
