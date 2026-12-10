//! A script: the assistant's turns, in the order the mock gives them.

use std::path::Path;

use anyhow::Context;
use serde::Deserialize;
use serde_json::Value;

/// One scenario, read from a JSON file in `scripts/`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    /// A request for a model whose name doesn't hold this is a side call, as
    /// is one with no tools.
    pub model: String,
    pub turns: Vec<Turn>,
}

/// One assistant message.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub content: Vec<Block>,
    /// Text the next request's `tool_result` must hold.
    #[serde(default)]
    pub expect_result: Option<String>,
}

/// A content block of an assistant message.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Block {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
}

impl Script {
    /// The script in the JSON file at `path`.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("couldn't read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("{} is not a script", path.display()))
    }
}
