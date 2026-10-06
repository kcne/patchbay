//! The words of a workflow and a patch: step kinds, outcomes, statuses, asks,
//! autonomy and harnesses.

use std::convert::Infallible;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::ParseError;

/// What a step does when a patch enters it.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepKind {
    /// A harness works on the worktree from a prompt.
    Agent,
    /// A shell command runs in the worktree.
    Shell,
    /// A person reviews the diff and the handoffs.
    Review,
    /// An agent sends the patch down one of the step's custom outcomes.
    Route,
    /// Starts several lanes at once, each in its own worktree.
    Fanout,
    /// A person or a judge picks one take of a fan-out.
    Pick,
    /// Merges the parts of a fan-out.
    Merge,
}

impl StepKind {
    /// The outcome an edge routes on when it names none.
    pub fn default_outcome(self) -> Option<Outcome> {
        match self {
            Self::Agent | Self::Shell | Self::Fanout | Self::Pick | Self::Merge => {
                Some(Outcome::Success)
            }
            Self::Review => Some(Outcome::Approve),
            // A route step only ends with its own custom outcomes.
            Self::Route => None,
        }
    }
}

impl fmt::Display for StepKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Agent => "agent",
            Self::Shell => "shell",
            Self::Review => "review",
            Self::Route => "route",
            Self::Fanout => "fanout",
            Self::Pick => "pick",
            Self::Merge => "merge",
        };
        f.write_str(name)
    }
}

/// The named result a run ends with; it picks the edge to take next.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Outcome {
    /// `success`
    Success,
    /// `fail`
    Fail,
    /// `approve`
    Approve,
    /// `changes`
    Changes,
    /// `discard`
    Discard,
    /// An outcome a route step defines itself, like `small`.
    Custom(String),
}

impl FromStr for Outcome {
    type Err = Infallible;

    fn from_str(on: &str) -> Result<Self, Self::Err> {
        Ok(Self::from(on.to_string()))
    }
}

impl From<String> for Outcome {
    fn from(on: String) -> Self {
        match on.as_str() {
            "success" => Self::Success,
            "fail" => Self::Fail,
            "approve" => Self::Approve,
            "changes" => Self::Changes,
            "discard" => Self::Discard,
            _ => Self::Custom(on),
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
            Self::Approve => "approve",
            Self::Changes => "changes",
            Self::Discard => "discard",
            Self::Custom(on) => on,
        };
        f.write_str(on)
    }
}

/// Where a patch stands, as its badge in the Patches view shows.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PatchStatus {
    /// Waiting to start.
    Queued,
    /// A run is in progress.
    Running,
    /// An ask is open for this patch.
    NeedsYou,
    /// A person paused it.
    Paused,
    /// It ended without reaching the end step.
    Failed,
    /// It reached the end step.
    Done,
}

impl fmt::Display for PatchStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::NeedsYou => "needs-you",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Done => "done",
        };
        f.write_str(name)
    }
}

/// Why a patch asks a person for something.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    /// An agent wants to use a tool that no permission rule decides.
    Permission,
    /// An agent asks the person something.
    Question,
    /// A review step wants a decision: approve, changes or discard.
    Review,
    /// A pick step waits for a person to pick a take.
    Pick,
    /// Patchbay halted the patch and needs a decision.
    Halted,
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
            Self::Halted => "halted",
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Autonomy {
    /// Ask for every permission that no permission rule explicitly allows.
    Manual,
    /// Manual plus a small built-in set of safe rules.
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
    Acp(String),
}

impl FromStr for HarnessId {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            _ => match text.strip_prefix("acp:") {
                Some(name) if !name.is_empty() => Ok(Self::Acp(name.to_string())),
                _ => Err(ParseError::UnknownHarness(text.to_string())),
            },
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
