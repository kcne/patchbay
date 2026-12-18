//! The words of a workflow and a patch: step kinds, outcomes, statuses, asks,
//! autonomy and harnesses.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::ParseError;

/// What runs in a terminal. A patch terminal, one of the patch's own beside
/// its runs' (D54), is a `Shell` or the `Conductor`.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TerminalKind {
    /// A harness: an agent or route step's run.
    Agent,
    /// A shell: a shell step's run, a service, or a shell tab (the person's
    /// `$SHELL` in the workdir).
    Shell,
    /// The patch's Conductor's harness (D53).
    Conductor,
}

/// What a step does when a patch enters it.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StepKind {
    /// A harness works on the workdir from a prompt.
    Agent,
    /// A shell command runs in the workdir.
    Shell,
    /// An agent sends the patch down one of the step's custom outcomes.
    Route,
    /// Runs several lanes at once, each in its own workdir, and joins them.
    Fanout,
}

impl StepKind {
    /// The outcome an edge routes on when it names none.
    pub fn default_outcome(self) -> Option<Outcome> {
        match self {
            Self::Agent | Self::Shell | Self::Fanout => Some(Outcome::Success),
            // A route step only ends with its own custom outcomes.
            Self::Route => None,
        }
    }

    /// The step kind with its indefinite article, for messages: "an agent", "a shell".
    pub(crate) fn with_article(self) -> String {
        match self {
            Self::Agent => format!("an {self}"),
            Self::Shell | Self::Route | Self::Fanout => format!("a {self}"),
        }
    }
}

impl fmt::Display for StepKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Agent => "agent",
            Self::Shell => "shell",
            Self::Route => "route",
            Self::Fanout => "fanout",
        };
        f.write_str(name)
    }
}

/// The named result a run ends with; it picks the edge to take next.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Outcome {
    /// `success`
    Success,
    /// `fail`
    Fail,
    /// `changes`: a review (D46) asked for changes.
    Changes,
    /// An outcome a route step defines itself, like `small`.
    Custom(CustomOutcome),
}

/// The name of a custom outcome; never one of the built-in names, so every
/// [`Outcome`] reads back as the same variant it was written as.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CustomOutcome(String);

impl CustomOutcome {
    /// Parses a custom outcome: a lowercase name of at most 63 characters
    /// (letters, digits, `-`, `_`, not starting with `-` or `_`) that is not a
    /// built-in name.
    pub fn new(on: impl Into<String>) -> Result<Self, ParseError> {
        let on = on.into();
        if !is_outcome_name(&on) {
            return Err(ParseError::OutcomeName(on));
        }
        if built_in_outcome(&on).is_some() {
            return Err(ParseError::BuiltInOutcome(on));
        }
        Ok(Self(on))
    }

    /// The outcome as written in the workflow.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for CustomOutcome {
    type Err = ParseError;

    fn from_str(on: &str) -> Result<Self, Self::Err> {
        Self::new(on)
    }
}

impl TryFrom<String> for CustomOutcome {
    type Error = ParseError;

    fn try_from(on: String) -> Result<Self, Self::Error> {
        Self::new(on)
    }
}

impl From<CustomOutcome> for String {
    fn from(on: CustomOutcome) -> Self {
        on.0
    }
}

impl fmt::Display for CustomOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `[a-z0-9][a-z0-9_-]*`, at most 63 characters (a DNS label's length).
fn is_outcome_name(on: &str) -> bool {
    let mut chars = on.chars();
    let starts_well = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    starts_well
        && on.len() <= 63
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn built_in_outcome(on: &str) -> Option<Outcome> {
    match on {
        "success" => Some(Outcome::Success),
        "fail" => Some(Outcome::Fail),
        "changes" => Some(Outcome::Changes),
        _ => None,
    }
}

impl FromStr for Outcome {
    type Err = ParseError;

    fn from_str(on: &str) -> Result<Self, Self::Err> {
        Self::try_from(on.to_string())
    }
}

impl TryFrom<String> for Outcome {
    type Error = ParseError;

    fn try_from(on: String) -> Result<Self, Self::Error> {
        match built_in_outcome(&on) {
            Some(built_in) => Ok(built_in),
            None => CustomOutcome::new(on).map(Self::Custom),
        }
    }
}

impl From<Outcome> for String {
    fn from(outcome: Outcome) -> Self {
        outcome.to_string()
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let on = match self {
            Self::Success => "success",
            Self::Fail => "fail",
            Self::Changes => "changes",
            Self::Custom(on) => on.as_str(),
        };
        f.write_str(on)
    }
}

impl JsonSchema for Outcome {
    fn schema_name() -> Cow<'static, str> {
        "Outcome".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "`success`, `fail`, `changes` (from a review), or a route step's custom outcome.",
            "type": "string",
            "pattern": "^[a-z0-9][a-z0-9_-]*$",
            "maxLength": 63
        })
    }
}

/// Where a patch stands, as its badge in the Patches view shows, computed
/// from the patch's state.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PatchStatus {
    /// Patchbay is working on it: a workdir or a run is under way.
    Running,
    /// Its phase ended with `success`: open, nothing asked. A person reads the
    /// output when they like, then sends the next message.
    Finished,
    /// It can't continue until a person answers an ask.
    NeedsYou,
    /// It waits on a wake-up, a limit or the orchestrator.
    Waiting,
    /// Someone paused it; nothing moves until it is resumed.
    Paused,
    /// Someone closed it.
    Closed,
}

impl fmt::Display for PatchStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::NeedsYou => "needs-you",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Closed => "closed",
        };
        f.write_str(name)
    }
}

/// Why a patch asks a person for something.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    /// An agent wants to use a tool that no permission rule decides.
    Permission,
    /// An agent asks the person something.
    Question,
    /// A reviewed run waits for a person to approve it or ask for changes.
    Review,
    /// A fan-out's pick join waits for a person to pick a take.
    Pick,
    /// A decision point: the phase can't go on until someone says what next.
    Next,
    /// Two open patches changed the same file.
    Overlap,
    /// An account ran out of a limit window.
    Limit,
    /// The agent sits at its prompt doing nothing.
    Idle,
    /// A run went past its step's time limit.
    Timeout,
}

impl fmt::Display for AskKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Review => "review",
            Self::Pick => "pick",
            Self::Next => "next",
            Self::Overlap => "overlap",
            Self::Limit => "limit",
            Self::Idle => "idle",
            Self::Timeout => "timeout",
        };
        f.write_str(name)
    }
}

/// How much a patch may do without asking, chosen when it starts.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Autonomy {
    /// Ask for every permission that no permission rule explicitly allows.
    Manual,
    /// The harness's own auto mode: it decides what is safe. Claude Code's `auto` for now.
    Auto,
    /// Allow everything except what a permission rule explicitly denies.
    Bypass,
}

impl fmt::Display for Autonomy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
            Self::Bypass => "bypass",
        };
        f.write_str(name)
    }
}

/// A harness: the agent CLI behind an agent, `claude-code`, `codex` or `acp:<name>`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum HarnessId {
    /// `claude-code`
    ClaudeCode,
    /// `codex`
    Codex,
    /// An ACP agent, `acp:<name>`.
    Acp(AcpName),
}

/// The name of an ACP agent, the `<name>` in `acp:<name>`. Never empty.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AcpName(String);

impl AcpName {
    /// Parses an ACP agent's name; fails on the empty string.
    pub fn new(name: impl Into<String>) -> Result<Self, ParseError> {
        let name = name.into();
        if name.is_empty() {
            return Err(ParseError::EmptyAcpName);
        }
        Ok(Self(name))
    }

    /// The name as written after `acp:`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AcpName {
    type Error = ParseError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(name)
    }
}

impl From<AcpName> for String {
    fn from(name: AcpName) -> Self {
        name.0
    }
}

impl fmt::Display for AcpName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for HarnessId {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            _ => text
                .strip_prefix("acp:")
                .and_then(|name| AcpName::new(name).ok())
                .map(Self::Acp)
                .ok_or_else(|| ParseError::UnknownHarness(text.to_string())),
        }
    }
}

impl TryFrom<String> for HarnessId {
    type Error = ParseError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<HarnessId> for String {
    fn from(harness: HarnessId) -> Self {
        harness.to_string()
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClaudeCode => f.write_str("claude-code"),
            Self::Codex => f.write_str("codex"),
            Self::Acp(name) => write!(f, "acp:{name}"),
        }
    }
}

impl JsonSchema for HarnessId {
    fn schema_name() -> Cow<'static, str> {
        "HarnessId".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "`claude-code`, `codex` or `acp:<name>`.",
            "type": "string",
            "pattern": "^(claude-code|codex|acp:.+)$"
        })
    }
}
