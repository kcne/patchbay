//! A workflow's steps, one struct per step kind with that kind's settings.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{HarnessId, StepId, StepKind};

/// One step, per kind (`kind = "agent"` …), with that kind's settings.
///
/// Serialized with its `kind` tag; read through `Workflow::from_toml`, which
/// picks the kind first so an unknown key keeps its full TOML path.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Step {
    /// A harness works on the worktree from a prompt.
    Agent(AgentStep),
    /// A shell command runs in the worktree.
    Shell(ShellStep),
    /// A person reviews the diff and the handoffs.
    Review(ReviewStep),
    /// An agent sends the patch down one of the step's custom outcomes.
    Route(RouteStep),
    /// Starts several lanes at once, each in its own worktree.
    Fanout(FanoutStep),
    /// A person or a judge picks one take of a fan-out.
    Pick(PickStep),
    /// Merges the parts of a fan-out.
    Merge(MergeStep),
}

impl Step {
    /// The step's id as written in the workflow.
    pub fn id(&self) -> &StepId {
        match self {
            Self::Agent(step) => &step.id,
            Self::Shell(step) => &step.id,
            Self::Review(step) => &step.id,
            Self::Route(step) => &step.id,
            Self::Fanout(step) => &step.id,
            Self::Pick(step) => &step.id,
            Self::Merge(step) => &step.id,
        }
    }

    /// The step's display label, if it has one.
    pub fn label(&self) -> Option<&str> {
        let label = match self {
            Self::Agent(step) => &step.label,
            Self::Shell(step) => &step.label,
            Self::Review(step) => &step.label,
            Self::Route(step) => &step.label,
            Self::Fanout(step) => &step.label,
            Self::Pick(step) => &step.label,
            Self::Merge(step) => &step.label,
        };
        label.as_deref()
    }

    /// What the step does when a patch enters it.
    pub fn kind(&self) -> StepKind {
        match self {
            Self::Agent(_) => StepKind::Agent,
            Self::Shell(_) => StepKind::Shell,
            Self::Review(_) => StepKind::Review,
            Self::Route(_) => StepKind::Route,
            Self::Fanout(_) => StepKind::Fanout,
            Self::Pick(_) => StepKind::Pick,
            Self::Merge(_) => StepKind::Merge,
        }
    }
}

/// `kind = "agent"`: a harness works on the worktree from a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentStep {
    /// The step's id.
    pub id: StepId,
    /// Display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The agent CLI that runs the step.
    pub harness: HarnessId,
    /// The model the harness uses; its own default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard the model thinks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The prompt, or a path to a prompt file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The handoff sections the run must write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffSpec>,
    /// The step's devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<Devices>,
}

/// `kind = "shell"`: a shell command runs in the worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShellStep {
    /// The step's id.
    pub id: StepId,
    /// Display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The command line to run.
    pub command: String,
}

/// `kind = "review"`: a person reviews the diff and the handoffs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewStep {
    /// The step's id.
    pub id: StepId,
    /// Display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// What the reviewer is asked to look at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// `kind = "route"`: an agent picks one of the step's custom outcomes, the
/// `on` values of the edges leaving it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RouteStep {
    /// The step's id.
    pub id: StepId,
    /// Display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The agent CLI that decides the route.
    pub harness: HarnessId,
    /// The model the harness uses; its own default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard the model thinks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The prompt, or a path to a prompt file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// `kind = "fanout"`: starts several lanes at once, each in its own worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FanoutStep {
    /// The step's id.
    pub id: StepId,
    /// Display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Takes (same work, pick one) or parts (divided work, merge all).
    pub mode: FanoutMode,
    /// One entry per lane.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<LaneSpec>,
    /// Parts mode: one lane per item of a handoff section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lanes_from: Option<LanesFrom>,
    /// Parts mode: this many lanes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    /// What happens to the fan-out when one lane fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_lane_fail: Option<OnLaneFail>,
}

/// `kind = "pick"`: a person or a judge picks one take of a fan-out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PickStep {
    /// The step's id.
    pub id: StepId,
    /// Display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The takes fan-out it closes.
    pub of: StepId,
    /// Who picks.
    pub picker: Picker,
    /// The harness and model that judge, when `picker = "judge"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<LaneSpec>,
    /// What the judge picks by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<String>,
}

/// `kind = "merge"`: merges the parts of a fan-out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MergeStep {
    /// The step's id.
    pub id: StepId,
    /// Display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The parts fan-out it closes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<StepId>,
    /// How the parts come together.
    pub merge: MergeBy,
    /// What happens on a merge conflict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<OnConflict>,
}

/// A lane's (or a judge's) harness and model: `{ harness = "codex", model = "gpt-5.3" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaneSpec {
    /// The agent CLI.
    pub harness: HarnessId,
    /// The model the harness uses; its own default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Where a parts fan-out reads its lanes: `{ step = "plan", section = "Subtasks" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LanesFrom {
    /// The step whose handoff lists the parts.
    pub step: StepId,
    /// The handoff section that lists them.
    pub section: String,
}

/// `handoff.required`: the handoff sections a run must write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffSpec {
    /// The `##` headings that must exist and not be empty.
    #[serde(default)]
    pub required: Vec<String>,
}

/// A step's devices. Only Permissions is typed so far; any other key is unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Devices {
    /// The Permissions device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Permissions>,
}

/// The Permissions device: a verdict per kind of tool use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    /// Writing files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<Verdict>,
    /// Running shell commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<Verdict>,
    /// Reaching the network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<Verdict>,
    /// Pushing with git.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_push: Option<Verdict>,
}

/// How hard the model thinks.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    /// `low`
    Low,
    /// `medium`
    Medium,
    /// `high`
    High,
}

/// A permission rule's answer.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// Let the agent go ahead.
    Allow,
    /// Raise a permission ask.
    Ask,
    /// Refuse.
    Deny,
}

/// What a fan-out's lanes do.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FanoutMode {
    /// Every lane does the same work; a pick step picks one take.
    Takes,
    /// The work is divided across lanes; a merge step merges the parts.
    Parts,
}

/// What a fan-out does when one lane fails.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnLaneFail {
    /// Keep the other lanes going.
    Continue,
    /// Run the failed lane once more.
    RetryOnce,
}

/// Who picks a take.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Picker {
    /// A person, through a pick ask.
    Human,
    /// An agent, the judge.
    Judge,
}

/// How a merge step brings the parts together.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MergeBy {
    /// Merge the lanes' branches with git.
    Git,
    /// Join the lanes' handoffs.
    Handoffs,
}

/// What a merge step does on a merge conflict.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OnConflict {
    /// Raise an ask.
    Ask,
    /// Let an agent resolve it.
    Agent,
}
