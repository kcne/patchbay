//! A workflow's steps, one struct per step kind with that kind's settings.

use std::borrow::Cow;
use std::num::NonZeroU32;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use super::file::table;
use crate::{HarnessId, Outcome, ParseError, SkillRef, StepId, StepKind};

/// One step, per kind (`kind = "agent"` …), with that kind's settings.
// Written with its `kind` tag, but read by `Workflow::from_toml`, which picks
// the kind first so an unknown key keeps its full TOML path.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Step {
    /// A harness works on the workdir from a prompt.
    Agent(AgentStep),
    /// A shell command runs in the workdir.
    Shell(ShellStep),
    /// An agent sends the patch down one of the step's custom outcomes.
    Route(RouteStep),
    /// Runs several lanes at once, each in its own workdir, and joins them.
    Fanout(FanoutStep),
}

impl Step {
    /// The step's id as written in the workflow.
    pub fn id(&self) -> &StepId {
        match self {
            Self::Agent(step) => &step.id,
            Self::Shell(step) => &step.id,
            Self::Route(step) => &step.id,
            Self::Fanout(step) => &step.id,
        }
    }

    /// The step's display label, if it has one.
    pub fn label(&self) -> Option<&str> {
        let label = match self {
            Self::Agent(step) => &step.label,
            Self::Shell(step) => &step.label,
            Self::Route(step) => &step.label,
            Self::Fanout(step) => &step.label,
        };
        label.as_deref()
    }

    /// What the step does when a patch enters it.
    pub fn kind(&self) -> StepKind {
        match self {
            Self::Agent(_) => StepKind::Agent,
            Self::Shell(_) => StepKind::Shell,
            Self::Route(_) => StepKind::Route,
            Self::Fanout(_) => StepKind::Fanout,
        }
    }

    /// The step's run cap, when set on the step.
    pub fn max_runs(&self) -> Option<NonZeroU32> {
        match self {
            Self::Agent(step) => step.max_runs,
            Self::Shell(step) => step.max_runs,
            Self::Route(step) => step.max_runs,
            Self::Fanout(step) => step.max_runs,
        }
    }

    /// The handoff sections a run of the step must write; only agent steps
    /// name any.
    pub(crate) fn required_sections(&self) -> &[String] {
        match self {
            Self::Agent(step) => step
                .handoff
                .as_ref()
                .map_or(&[], |handoff| handoff.required.as_slice()),
            Self::Shell(_) | Self::Route(_) | Self::Fanout(_) => &[],
        }
    }

    /// The step's review, if it has one.
    pub fn review(&self) -> Option<&Review> {
        let review = match self {
            Self::Agent(step) => &step.review,
            Self::Shell(step) => &step.review,
            Self::Route(step) => &step.review,
            Self::Fanout(step) => &step.review,
        };
        review.as_ref()
    }

    /// The step with an empty `permissions` table dropped, since it allows,
    /// asks and denies nothing: what the fingerprint hashes.
    pub(super) fn without_empty_permissions(&self) -> Self {
        let mut step = self.clone();
        let permissions = match &mut step {
            Self::Agent(step) => &mut step.permissions,
            Self::Route(step) => &mut step.permissions,
            Self::Shell(_) | Self::Fanout(_) => return step,
        };
        if permissions.as_ref().is_some_and(Permissions::is_empty) {
            *permissions = None;
        }
        step
    }

    /// True when a run of this step can end with `outcome`: its kind's
    /// outcomes, plus `changes` when it is reviewed.
    pub fn can_end_with(&self, outcome: &Outcome) -> bool {
        let by_kind = match self.kind() {
            StepKind::Agent | StepKind::Shell | StepKind::Fanout => {
                matches!(outcome, Outcome::Success | Outcome::Fail)
            }
            StepKind::Route => matches!(outcome, Outcome::Custom(_)),
        };
        by_kind || (*outcome == Outcome::Changes && self.review().is_some())
    }
}

/// `kind = "agent"`: a harness works on the workdir from a prompt.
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
    /// The skill the run starts with; a `prompt` alongside it is the skill's arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillRef>,
    /// The prompt text. Long or reusable prompts are skills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The handoff sections the run must write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffSpec>,
    /// The step's devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<Devices>,
    /// What the agent may do, must ask about and may never do, in the
    /// harness's rule syntax (D15).
    #[serde(
        default,
        deserialize_with = "table",
        skip_serializing_if = "Option::is_none"
    )]
    pub permissions: Option<Permissions>,
    /// How many runs the step may have; the workflow's `max_runs` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<NonZeroU32>,
    /// How the step's runs talk to their harness; headless when absent.
    #[serde(default, skip_serializing_if = "StepMode::is_headless")]
    pub mode: StepMode,
    /// Who approves a run before it is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
}

/// `kind = "shell"`: a shell command runs in the workdir.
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
    /// How many runs the step may have; the workflow's `max_runs` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<NonZeroU32>,
    /// Who approves a run before it is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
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
    /// The skill the run starts with; a `prompt` alongside it is the skill's arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillRef>,
    /// The prompt text. Long or reusable prompts are skills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// What the agent may do, must ask about and may never do, in the
    /// harness's rule syntax (D15).
    #[serde(
        default,
        deserialize_with = "table",
        skip_serializing_if = "Option::is_none"
    )]
    pub permissions: Option<Permissions>,
    /// How many runs the step may have; the workflow's `max_runs` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<NonZeroU32>,
    /// How the step's runs talk to their harness; headless when absent.
    #[serde(default, skip_serializing_if = "StepMode::is_headless")]
    pub mode: StepMode,
    /// Who approves a run before it is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
}

/// `kind = "fanout"`: runs several lanes at once, each in its own workdir,
/// and joins them (D41).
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
    /// How the lanes end: a pick for takes, a merge for parts.
    pub join: Join,
    /// How many runs the step may have; the workflow's `max_runs` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<NonZeroU32>,
    /// Who approves a run before it is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
}

/// `review = { by, rounds, scope }` on a step: its run isn't done until a
/// person or a judge approves it (D46).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ReviewFile", into = "ReviewFile")]
pub struct Review {
    /// Who approves.
    pub by: Reviewer,
    /// How many times Changes continues the run before it ends with
    /// `changes`; None: until approved.
    pub rounds: Option<NonZeroU32>,
    /// What is reviewed: the run's diff or the whole phase's.
    pub scope: ReviewScope,
}

/// Who approves a reviewed run.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reviewer {
    /// A person, through a review ask.
    Human,
    /// An agent with this harness and model.
    Judge(LaneSpec),
}

/// What a review looks at.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReviewScope {
    /// The run's own diff.
    #[default]
    Run,
    /// The whole phase's diff.
    Phase,
}

/// How a fan-out ends (D41): `{ pick = … }` for takes, `{ merge = … }` for parts.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "JoinFile", into = "JoinFile")]
pub enum Join {
    /// One take is picked.
    Pick {
        /// Who picks.
        picker: Picker,
    },
    /// The parts are merged.
    Merge {
        /// How the parts come together.
        by: MergeBy,
        /// What happens on a merge conflict.
        on_conflict: Option<OnConflict>,
    },
}

/// Who picks a take.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picker {
    /// A person, through a pick ask.
    Human,
    /// An agent with this harness and model, picking by `criteria`.
    Judge {
        /// The judge's harness and model.
        judge: LaneSpec,
        /// What the judge picks by.
        criteria: Option<String>,
    },
}

/// `human` or `judge`: who reviews or picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum By {
    /// A person.
    Human,
    /// An agent, named by `judge`.
    Judge,
}

/// `review = { by, rounds, scope }`: a run isn't done until it is approved
/// (D46). `by = "judge"` comes with a `judge` table.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Review")]
struct ReviewFile {
    /// Who approves: `human` or `judge`.
    by: By,
    /// The judge's harness and model; only with `by = "judge"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    judge: Option<LaneSpec>,
    /// How many times Changes continues the run before it ends with
    /// `changes`; until approved when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rounds: Option<NonZeroU32>,
    /// `run` (the default) or `phase`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<ReviewScope>,
}

/// How a fan-out ends: `pick` for takes, `merge` for parts, each with the keys
/// that go with it.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Join")]
struct JoinFile {
    /// Takes: who picks, `human` or `judge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pick: Option<By>,
    /// The judge's harness and model; only with `pick = "judge"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    judge: Option<LaneSpec>,
    /// What the judge picks by; only with `pick = "judge"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    criteria: Option<String>,
    /// Parts: how they come together, `git` or `handoffs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merge: Option<MergeBy>,
    /// What happens on a merge conflict; only with `merge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    on_conflict: Option<OnConflict>,
}

impl TryFrom<ReviewFile> for Review {
    type Error = String;

    fn try_from(file: ReviewFile) -> Result<Self, Self::Error> {
        let by = match (file.by, file.judge) {
            (By::Human, None) => Reviewer::Human,
            (By::Judge, Some(judge)) => Reviewer::Judge(judge),
            (By::Judge, None) => return Err("`by = \"judge\"` needs a `judge` table".to_string()),
            (By::Human, Some(_)) => {
                return Err("a `judge` table goes with `by = \"judge\"` only".to_string());
            }
        };
        Ok(Self {
            by,
            rounds: file.rounds,
            scope: file.scope.unwrap_or_default(),
        })
    }
}

impl From<Review> for ReviewFile {
    /// Defaults are left out, so writing a review back adds nothing to it.
    fn from(review: Review) -> Self {
        let (by, judge) = match review.by {
            Reviewer::Human => (By::Human, None),
            Reviewer::Judge(judge) => (By::Judge, Some(judge)),
        };
        Self {
            by,
            judge,
            rounds: review.rounds,
            scope: (review.scope != ReviewScope::default()).then_some(review.scope),
        }
    }
}

impl TryFrom<JoinFile> for Join {
    type Error = String;

    fn try_from(file: JoinFile) -> Result<Self, Self::Error> {
        let JoinFile {
            pick,
            judge,
            criteria,
            merge,
            on_conflict,
        } = file;
        match (pick, merge) {
            (Some(_), Some(_)) | (None, None) => {
                Err("a join is either `pick` or `merge`".to_string())
            }
            (Some(_), None) if on_conflict.is_some() => {
                Err("`on_conflict` goes with `merge` only".to_string())
            }
            (Some(By::Human), None) if judge.is_some() || criteria.is_some() => {
                Err("`judge` and `criteria` go with `pick = \"judge\"` only".to_string())
            }
            (Some(By::Human), None) => Ok(Self::Pick {
                picker: Picker::Human,
            }),
            (Some(By::Judge), None) => {
                let judge =
                    judge.ok_or_else(|| "`pick = \"judge\"` needs a `judge` table".to_string())?;
                Ok(Self::Pick {
                    picker: Picker::Judge { judge, criteria },
                })
            }
            (None, Some(_)) if judge.is_some() || criteria.is_some() => {
                Err("`judge` and `criteria` go with `pick = \"judge\"` only".to_string())
            }
            (None, Some(by)) => Ok(Self::Merge { by, on_conflict }),
        }
    }
}

impl From<Join> for JoinFile {
    fn from(join: Join) -> Self {
        let empty = Self {
            pick: None,
            judge: None,
            criteria: None,
            merge: None,
            on_conflict: None,
        };
        match join {
            Join::Pick {
                picker: Picker::Human,
            } => Self {
                pick: Some(By::Human),
                ..empty
            },
            Join::Pick {
                picker: Picker::Judge { judge, criteria },
            } => Self {
                pick: Some(By::Judge),
                judge: Some(judge),
                criteria,
                ..empty
            },
            Join::Merge { by, on_conflict } => Self {
                merge: Some(by),
                on_conflict,
                ..empty
            },
        }
    }
}

impl JsonSchema for Review {
    fn schema_name() -> Cow<'static, str> {
        ReviewFile::schema_name()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        ReviewFile::json_schema(generator)
    }
}

impl JsonSchema for Join {
    fn schema_name() -> Cow<'static, str> {
        JoinFile::schema_name()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        JoinFile::json_schema(generator)
    }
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

/// A step's devices. None is typed yet; any key is unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Devices {}

/// `permissions = { allow, ask, deny }` on a step: rules in the harness's own
/// syntax, compiled into the per-run settings on top of the user's own (D15).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    /// What the agent may do without asking.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<PermissionRule>,
    /// What raises a permission ask.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ask: Vec<PermissionRule>,
    /// What the agent may never do; wins over `allow` and `ask`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<PermissionRule>,
}

impl Permissions {
    /// True when no list has a rule: the same as no `permissions` at all.
    pub(super) fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.ask.is_empty() && self.deny.is_empty()
    }
}

/// One permission rule as written (`"Bash(cargo *)"`); opaque to Patchbay,
/// except that it is never blank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PermissionRule(String);

impl PermissionRule {
    /// Wraps a rule as the harness writes it; fails on a blank one, which no
    /// harness reads as a rule.
    pub fn new(rule: impl Into<String>) -> Result<Self, ParseError> {
        let rule = rule.into();
        if rule.trim().is_empty() {
            return Err(ParseError::BlankPermissionRule);
        }
        Ok(Self(rule))
    }

    /// The rule as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PermissionRule {
    type Error = ParseError;

    fn try_from(rule: String) -> Result<Self, Self::Error> {
        Self::new(rule)
    }
}

impl From<PermissionRule> for String {
    fn from(rule: PermissionRule) -> Self {
        rule.0
    }
}

impl JsonSchema for PermissionRule {
    fn schema_name() -> Cow<'static, str> {
        "PermissionRule".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "One rule in the harness's own syntax, like `Bash(cargo *)`; never blank.",
            "type": "string",
            "pattern": "\\S"
        })
    }
}

/// How an agent or route step's runs talk to their harness (D14).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StepMode {
    /// `claude -p`: no terminal anyone types into. The default until
    /// `terminal.attach` lands.
    #[default]
    Headless,
    /// A real session in a terminal.
    Interactive,
}

impl StepMode {
    /// True for the default, which a written workflow leaves out.
    fn is_headless(&self) -> bool {
        *self == Self::Headless
    }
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
    /// Every lane does the same work; the join picks one take.
    Takes,
    /// The work is divided across lanes; the join merges the parts.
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

/// How a parts fan-out's merge brings the parts together.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MergeBy {
    /// Merge the lanes' branches with git.
    Git,
    /// Join the lanes' handoffs.
    Handoffs,
}

/// What a merge does on a merge conflict.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OnConflict {
    /// Raise an ask.
    Ask,
    /// Let an agent resolve it.
    Agent,
}
