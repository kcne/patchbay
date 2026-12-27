//! A workflow's `[conductor]` table: how the patch's Conductor is set up and
//! which milestone notes it gets (D53).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Effort;
use crate::{HarnessId, SkillRef};

/// `[conductor]`: every key is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConductorSpec {
    /// The agent CLI the Conductor is; Claude Code when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    /// The model it uses; the person's default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard the model thinks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The milestone notes it gets; all four when absent, none when empty.
    #[serde(default = "Milestone::all")]
    pub milestones: Vec<Milestone>,
    /// The skill it starts with; a `prompt` alongside it is the skill's arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillRef>,
    /// The prompt it starts with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// A moment of a workflow phase the Conductor is told of.
#[non_exhaustive]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Milestone {
    /// A step's run started.
    StepStarted,
    /// A step's run is done.
    StepFinished,
    /// An ask went to the ask queue.
    AskOpened,
    /// The phase ended.
    PhaseEnded,
}

impl Milestone {
    /// Every milestone.
    pub fn all() -> Vec<Self> {
        todo!()
    }
}
