//! Newtype IDs. pb-core never creates runtime IDs: the daemon generates them
//! and passes them in through commands.

use std::borrow::Cow;
use std::fmt;
use std::num::NonZeroU32;
use std::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ParseError;

/// Declares an ID that wraps a [`Uuid`] made by the daemon.
macro_rules! uuid_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// Wraps an id the daemon generated.
            pub fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }

            /// The underlying [`Uuid`].
            pub fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl JsonSchema for $name {
            fn schema_name() -> Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!({ "type": "string", "format": "uuid" })
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

uuid_id!(
    /// A patch: one piece of work going through a workflow.
    PatchId
);
uuid_id!(
    /// A terminal: the process behind a run, in a PTY.
    TerminalId
);
uuid_id!(
    /// An ask: a question a patch puts to a person in the ask queue.
    AskId
);
uuid_id!(
    /// A repo: a git repository registered with Patchbay.
    RepoId
);

/// Declares an ID written by hand in a workflow file; never empty. `check`
/// turns down any other text the id can't hold, and `schema` is its JSON Schema.
macro_rules! text_id {
    ($(#[$doc:meta])* $name:ident, $kind:literal, $check:expr, $schema:tt) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Parses an id; fails on the empty string, and on text the id can't hold.
            pub fn new(id: impl Into<String>) -> Result<Self, ParseError> {
                let id = id.into();
                if id.is_empty() {
                    return Err(ParseError::EmptyId { kind: $kind });
                }
                let check: fn(String) -> Result<String, ParseError> = $check;
                check(id).map(Self)
            }

            /// The id as written in the workflow.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ParseError;

            fn try_from(id: String) -> Result<Self, Self::Error> {
                Self::new(id)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl JsonSchema for $name {
            fn schema_name() -> Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!($schema)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

text_id!(
    /// A step's id as written in the workflow (`id = "plan"`): a slug of
    /// lowercase ASCII letters, digits, `-` and `_`. Never `/`, `#` or `.`,
    /// which run keys use as separators (`p1/research#1/reader.2#1`).
    StepId,
    "step",
    slug,
    { "type": "string", "pattern": "^[a-z0-9_-]+$" }
);
text_id!(
    /// A harness's own conversation id (Claude Code's session id), which
    /// Resume continues (D37).
    SessionId,
    "session",
    Ok,
    { "type": "string", "minLength": 1 }
);
text_id!(
    /// A workflow's file stem (`feature.toml` → `feature`).
    WorkflowId,
    "workflow",
    Ok,
    { "type": "string", "minLength": 1 }
);

text_id!(
    /// A skill's name, the part of a step's [`SkillRef`] after its source
    /// (`skill = "project:plan"`, D51): the Agent Skills rule, 1–64 of lowercase ASCII letters, digits and `-`, never leading,
    /// trailing or doubled (D49).
    SkillName,
    "skill",
    agent_skills_name,
    { "type": "string", "pattern": "^[a-z0-9]+(-[a-z0-9]+)*$", "maxLength": 64 }
);

/// Where a step's skill comes from (D51).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillSource {
    /// The repo's own skill, committed with it.
    Project,
    /// The person's skill library, `~/.patchbay/skills/`.
    Library,
}

/// A step's skill with its source, `<source>:<name>` (`project:review`) (D51).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SkillRef {
    source: SkillSource,
    name: SkillName,
}

impl SkillRef {
    /// Parses `<source>:<name>`; splits at the first `:`, the source reads the rest.
    pub fn new(text: impl Into<String>) -> Result<Self, ParseError> {
        let text = text.into();
        let Some((source, name)) = text.split_once(':') else {
            return Err(ParseError::UnknownSkillSource { reference: text });
        };
        let source = match source {
            "project" => SkillSource::Project,
            "library" => SkillSource::Library,
            _ => return Err(ParseError::UnknownSkillSource { reference: text }),
        };
        // An empty name breaks the naming rule; say so rather than "empty id".
        if name.is_empty() {
            return Err(ParseError::InvalidSkillName {
                name: String::new(),
            });
        }
        let name = SkillName::new(name)?;
        Ok(Self { source, name })
    }

    /// Where the skill comes from.
    pub fn source(&self) -> SkillSource {
        self.source
    }

    /// The skill's name.
    pub fn name(&self) -> &SkillName {
        &self.name
    }
}

impl TryFrom<String> for SkillRef {
    type Error = ParseError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(text)
    }
}

impl From<SkillRef> for String {
    fn from(skill: SkillRef) -> Self {
        skill.to_string()
    }
}

impl fmt::Display for SkillRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let source = match self.source {
            SkillSource::Project => "project",
            SkillSource::Library => "library",
        };
        write!(f, "{source}:{}", self.name.as_str())
    }
}

impl FromStr for SkillRef {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl JsonSchema for SkillRef {
    fn schema_name() -> Cow<'static, str> {
        "SkillRef".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "string", "pattern": "^(project|library):[a-z0-9]+(-[a-z0-9]+)*$", "maxLength": 72 })
    }
}

/// `name` when it follows the Agent Skills naming rule: at most 64 lowercase
/// ASCII letters, digits and `-`, with no `-` at either end or twice in a row.
fn agent_skills_name(name: String) -> Result<String, ParseError> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    let valid = name.len() <= 64
        && name.chars().all(allowed)
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--");
    if valid {
        Ok(name)
    } else {
        Err(ParseError::InvalidSkillName { name })
    }
}

/// `id` when it is a slug: lowercase ASCII letters, digits, `-` and `_`.
fn slug(id: String) -> Result<String, ParseError> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    if id.chars().all(allowed) {
        Ok(id)
    } else {
        Err(ParseError::InvalidStepId { id })
    }
}

/// One execution of a step in a patch; starts at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct RunNumber(NonZeroU32);

impl RunNumber {
    /// The first run of a step.
    pub const FIRST: Self = Self(NonZeroU32::MIN);

    /// Parses a run number; fails on 0.
    pub fn new(n: u32) -> Result<Self, ParseError> {
        NonZeroU32::new(n)
            .map(Self)
            .ok_or(ParseError::ZeroRunNumber)
    }

    /// The run number as a plain integer.
    pub fn get(self) -> u32 {
        self.0.get()
    }

    /// The run a loop starts when it enters the step again.
    ///
    /// Saturates at `u32::MAX`; a run cap stops a patch long before that.
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl TryFrom<u32> for RunNumber {
    type Error = ParseError;

    fn try_from(n: u32) -> Result<Self, Self::Error> {
        Self::new(n)
    }
}

impl From<RunNumber> for u32 {
    fn from(run: RunNumber) -> Self {
        run.get()
    }
}

impl fmt::Display for RunNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Declares an ID that is a position in a workflow list.
macro_rules! index_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug,
            Clone,
            Copy,
            PartialEq,
            Eq,
            Hash,
            PartialOrd,
            Ord,
            Serialize,
            Deserialize,
            JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(u32);

        impl $name {
            /// Wraps a position in the list.
            pub fn new(index: u32) -> Self {
                Self(index)
            }

            /// The position as a plain integer.
            pub fn get(self) -> u32 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

index_id!(
    /// An edge's position in the workflow's `[[edge]]` list. Stable for a
    /// patch because the patch pins the workflow's fingerprint.
    EdgeId
);
index_id!(
    /// A lane's position in its fan-out's `lanes` list.
    LaneId
);

/// A phase's number in its patch, from 1. Displays as `p1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PhaseNumber(NonZeroU32);

impl PhaseNumber {
    /// A patch's first phase, started from its brief.
    pub const FIRST: Self = Self(NonZeroU32::MIN);

    /// Phase `n`, as a stored event names it.
    pub(crate) fn new(n: NonZeroU32) -> Self {
        Self(n)
    }

    /// The phase number, as a stored event names it.
    pub(crate) fn as_non_zero(self) -> NonZeroU32 {
        self.0
    }

    /// The phase after this one.
    pub(crate) fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// The phase number as a plain integer.
    pub fn get(self) -> u32 {
        self.0.get()
    }
}

impl fmt::Display for PhaseNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "p{}", self.0)
    }
}

/// One level of a run key: an optional lane, a step and the run's number.
/// Displays as `impl#2`, or `reader.2#1` in lane 2.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunSegment {
    /// The lane the run is in, for a lane's run.
    pub lane: Option<LaneId>,
    /// The step the run carries out.
    pub step: StepId,
    /// Which run of that step, from 1.
    pub n: RunNumber,
}

impl fmt::Display for RunSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.step.as_str())?;
        if let Some(lane) = self.lane {
            write!(f, ".{lane}")?;
        }
        write!(f, "#{}", self.n)
    }
}

/// A run's place in its phase's tree of runs (D44): `p1/impl#2` for a step's
/// run, `p1/research#1/reader.2#1` for a run spawned under another.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RunKey {
    /// The phase the run belongs to.
    pub phase: PhaseNumber,
    /// From the phase's top-level run down to this one.
    pub path: Vec<RunSegment>,
}

impl StepId {
    /// The one step of a session phase, which runs as `session#1`, `#2`...
    pub(crate) fn session() -> Self {
        Self("session".to_string())
    }
}

impl WorkflowId {
    /// What the phase caps count a session phase as.
    pub(crate) fn session() -> Self {
        Self("session".to_string())
    }
}

impl RunKey {
    /// The key of run `n` of `step`, spawned by the phase's graph.
    pub fn graph(phase: PhaseNumber, step: StepId, n: RunNumber) -> Self {
        Self {
            phase,
            path: vec![RunSegment {
                lane: None,
                step,
                n,
            }],
        }
    }
}

impl fmt::Display for RunKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.phase)?;
        for segment in &self.path {
            write!(f, "/{segment}")?;
        }
        Ok(())
    }
}

impl TryFrom<String> for RunKey {
    type Error = ParseError;

    fn try_from(key: String) -> Result<Self, Self::Error> {
        key.parse()
    }
}

impl From<RunKey> for String {
    fn from(key: RunKey) -> Self {
        key.to_string()
    }
}

impl JsonSchema for RunKey {
    fn schema_name() -> Cow<'static, str> {
        "RunKey".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "string", "pattern": "^s[1-9][0-9]*(/[a-z0-9_-]+(\\.[0-9]+)?#[1-9][0-9]*)*$" })
    }
}

impl FromStr for RunKey {
    type Err = ParseError;

    /// Parses a run key with the rules `Display` writes it with:
    /// `p<phase>`, then one `/<step>[.<lane>]#<n>` per level.
    fn from_str(key: &str) -> Result<Self, Self::Err> {
        let invalid = || ParseError::InvalidRunKey {
            key: key.to_string(),
        };
        let mut parts = key.split('/');
        let phase = parts
            .next()
            .and_then(|phase| phase.strip_prefix('p'))
            .and_then(positive)
            .map(PhaseNumber)
            .ok_or_else(invalid)?;
        let path = parts
            .map(|segment| run_segment(segment).ok_or_else(invalid))
            .collect::<Result<Vec<_>, _>>()?;
        if path.is_empty() {
            return Err(invalid());
        }
        Ok(Self { phase, path })
    }
}

/// Parses `<step>[.<lane>]#<n>`, as `RunSegment`'s `Display` writes it.
/// Step ids are slugs, so the separators can't appear inside one.
fn run_segment(segment: &str) -> Option<RunSegment> {
    let (head, n) = segment.split_once('#')?;
    let n = RunNumber(positive(n)?);
    let (step, lane) = match head.split_once('.') {
        Some((step, lane)) => (step, Some(LaneId(natural(lane)?))),
        None => (head, None),
    };
    let step = StepId::new(step).ok()?;
    Some(RunSegment { lane, step, n })
}

/// A number as `Display` writes one: decimal digits, no sign, no leading zero.
fn natural(text: &str) -> Option<u32> {
    let canonical = text.chars().all(|c| c.is_ascii_digit())
        && !text.is_empty()
        && (text == "0" || !text.starts_with('0'));
    if canonical { text.parse().ok() } else { None }
}

/// A number from 1, as `Display` writes one.
fn positive(text: &str) -> Option<NonZeroU32> {
    natural(text).and_then(NonZeroU32::new)
}

/// A git commit id, in hex: a workdir's base or a restore point.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommitSha(String);

impl CommitSha {
    /// Wraps a commit id the daemon read from git.
    pub fn new(sha: impl Into<String>) -> Self {
        Self(sha.into())
    }

    /// The commit id in hex.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The hash of a handoff file's content, as the daemon read it; the store
/// keeps the content under it (D8).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HandoffSha(String);

impl HandoffSha {
    /// Wraps the hash the daemon computed.
    pub fn new(sha: impl Into<String>) -> Self {
        Self(sha.into())
    }

    /// The hash in hex.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_keys_display_as_paths() {
        let step = |id: &str| StepId::new(id).unwrap();
        let run = |n: u32| RunNumber::new(n).unwrap();
        let graph_run = RunKey::graph(PhaseNumber::FIRST, step("impl"), run(2));
        let lane_run = RunKey {
            phase: PhaseNumber::FIRST,
            path: vec![
                RunSegment {
                    lane: None,
                    step: step("research"),
                    n: run(1),
                },
                RunSegment {
                    lane: Some(LaneId::new(2)),
                    step: step("reader"),
                    n: run(1),
                },
            ],
        };

        let shown = [graph_run.to_string(), lane_run.to_string()];

        assert_eq!(shown, ["p1/impl#2", "p1/research#1/reader.2#1"]);
    }

    #[test]
    fn run_keys_read_p_then_the_phase_number() {
        let step = StepId::new("impl").unwrap();
        let run = RunNumber::new(1).unwrap();

        let key = RunKey::graph(PhaseNumber::FIRST, step, run);

        assert_eq!(key.to_string(), "p1/impl#1");
        assert_eq!("p12/impl#1".parse::<RunKey>().unwrap().phase.get(), 12);
    }

    #[test]
    fn a_key_with_the_old_s_prefix_is_refused() {
        let parsed = "s1/impl#1".parse::<RunKey>();

        assert!(parsed.is_err());
    }

    #[test]
    fn run_keys_parse_back_from_their_paths() {
        for key in [
            "p1/impl#2",
            "p1/research#1/reader.2#1",
            "p12/code-review#10",
        ] {
            let parsed: RunKey = key.parse().unwrap();

            assert_eq!(parsed.to_string(), key);
        }
    }

    #[test]
    fn run_key_parse_rejects_malformed_keys() {
        let malformed = [
            "",
            "impl#2",
            "1/impl#2",
            "p0/impl#2",
            "sx/impl#2",
            "p1",
            "p1/",
            "p1//impl#2",
            "p1/impl#2/",
            "p1/impl",
            "p1/impl#0",
            "p1/impl#x",
            "p1/#1",
            "p1/reader.x#1",
            "p1/reader.#1",
            "p1/Impl#1",
        ];

        for key in malformed {
            assert!(key.parse::<RunKey>().is_err(), "`{key}` parsed");
        }
    }
}
