//! A workflow's `[conductor]` table: how the patch's Conductor is set up and
//! which milestone notes it gets (D53).

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use super::Effort;
use crate::{HarnessId, SkillRef};

/// `[conductor]`: every key is optional.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
    #[serde(
        default = "Milestone::all",
        deserialize_with = "distinct",
        skip_serializing_if = "Milestone::is_all"
    )]
    pub milestones: Vec<Milestone>,
    /// The skill it starts with; a `prompt` alongside it is the skill's arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillRef>,
    /// The prompt it starts with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

// Not derived: an absent `milestones` is all of them, not none.
impl Default for ConductorSpec {
    fn default() -> Self {
        Self {
            harness: None,
            model: None,
            effort: None,
            milestones: Milestone::all(),
            skill: None,
            prompt: None,
        }
    }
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
        vec![
            Self::StepStarted,
            Self::StepFinished,
            Self::AskOpened,
            Self::PhaseEnded,
        ]
    }

    fn is_all(milestones: &[Self]) -> bool {
        milestones == Self::all()
    }

    /// The name a workflow file writes.
    fn name(self) -> &'static str {
        match self {
            Self::StepStarted => "step-started",
            Self::StepFinished => "step-finished",
            Self::AskOpened => "ask-opened",
            Self::PhaseEnded => "phase-ended",
        }
    }
}

/// Reads the list sorted, so the order it was written in changes nothing;
/// one listed twice is a mistake.
fn distinct<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Milestone>, D::Error> {
    let mut milestones = Vec::<Milestone>::deserialize(deserializer)?;
    milestones.sort();
    if let Some(pair) = milestones.windows(2).find(|pair| pair[0] == pair[1]) {
        return Err(serde::de::Error::custom(format!(
            "`{}` is listed twice",
            pair[0].name()
        )));
    }
    Ok(milestones)
}
