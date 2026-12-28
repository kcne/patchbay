//! `cargo xtask ledger`: one row per run of this repo's patches, so a change to
//! the meta-harness can be judged by what it did to time, rounds and tokens.

use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Where the ledger reads from and which repo it is for.
#[derive(Debug, Clone)]
pub struct Sources {
    /// Patchbay's `patches/` folder.
    pub patches: PathBuf,
    /// Claude Code's `projects/` folder, where the transcripts are.
    pub transcripts: PathBuf,
    /// The main checkout; the ledger is its `.ledger/runs.jsonl`.
    pub repo: PathBuf,
}

/// One run; a line of the ledger, keyed by `patch` and `run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub patch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<u32>,
    pub run: String,
    pub step: String,
    pub started: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Absent for a run with no agent session, such as a shell step.
    #[serde(flatten)]
    pub usage: Option<Usage>,
    /// The meta-harness version at the commit the patch started from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// What a run's harness session used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub turns: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

/// Brings the ledger up to date with the sources and returns every row.
pub fn update(_sources: &Sources) -> Result<Vec<Row>> {
    todo!()
}

/// One line per issue: runs, extra rounds, minutes, tokens.
pub fn summary(_rows: &[Row]) -> String {
    todo!()
}
