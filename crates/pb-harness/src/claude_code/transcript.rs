//! What a session's transcript says it used (#382).

use std::collections::HashMap;
use std::io::BufRead;

use serde_json::Value;

/// What a session's transcript says it used: the `done` frame's turns and tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TranscriptUsage {
    /// User prompts.
    pub turns: u32,
    /// Input tokens.
    pub input_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Tokens read from the prompt cache.
    pub cache_read_tokens: u64,
    /// Tokens written to the prompt cache.
    pub cache_creation_tokens: u64,
}

/// Sums a transcript's turns and tokens.
///
/// A turn is a `user` line that is a real prompt: not a tool result, not a
/// meta line (hooks, slash commands), not a sidechain's, not the "Request
/// interrupted" note. Claude Code writes one line per content block, each
/// repeating its message's `usage`, so tokens count once per message id (the
/// last line's `usage` wins). A line that does not parse, such as the last
/// of a transcript cut mid-write, is skipped.
pub fn transcript_usage(reader: impl BufRead) -> TranscriptUsage {
    let mut turns = 0;
    let mut by_message: HashMap<String, Value> = HashMap::new();
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if entry["isSidechain"] == true {
            continue;
        }
        match entry["type"].as_str() {
            Some("user") if is_prompt(&entry) => turns += 1,
            Some("assistant") => {
                if let Some(id) = entry["message"]["id"].as_str() {
                    by_message.insert(id.to_string(), entry["message"]["usage"].clone());
                }
            }
            _ => {}
        }
    }
    let sum = |field: &str| -> u64 {
        by_message
            .values()
            .map(|usage| usage[field].as_u64().unwrap_or(0))
            .sum()
    };
    TranscriptUsage {
        turns,
        input_tokens: sum("input_tokens"),
        output_tokens: sum("output_tokens"),
        cache_read_tokens: sum("cache_read_input_tokens"),
        cache_creation_tokens: sum("cache_creation_input_tokens"),
    }
}

/// True for a `user` line a person typed.
fn is_prompt(entry: &Value) -> bool {
    if entry["isMeta"] == true {
        return false;
    }
    match &entry["message"]["content"] {
        Value::String(text) => !text.starts_with(INTERRUPTED),
        Value::Array(blocks) => blocks.iter().any(|block| match block["type"].as_str() {
            Some("text") => !block["text"]
                .as_str()
                .unwrap_or("")
                .starts_with(INTERRUPTED),
            Some("image") => true,
            _ => false,
        }),
        _ => false,
    }
}

const INTERRUPTED: &str = "[Request interrupted";

#[cfg(test)]
mod tests {
    use super::*;

    /// A short session: two prompts, a tool result and a meta line between
    /// them, three assistant messages (the first on two lines, as Claude
    /// Code writes one line per content block).
    const SESSION: &str = include_str!("../../tests/fixtures/transcript-session-2.1.296.jsonl");

    #[test]
    fn transcript_usage_sums_turns_and_tokens() {
        let usage = transcript_usage(SESSION.as_bytes());

        assert_eq!(
            usage,
            TranscriptUsage {
                turns: 3,
                input_tokens: 15,
                output_tokens: 32,
                cache_read_tokens: 410,
                cache_creation_tokens: 60,
            }
        );
    }

    #[test]
    fn a_transcript_cut_mid_line_still_sums_the_whole_lines() {
        let cut = &SESSION[..SESSION.len() - 40];

        let usage = transcript_usage(cut.as_bytes());

        assert_eq!(
            usage,
            TranscriptUsage {
                turns: 2,
                input_tokens: 13,
                output_tokens: 25,
                cache_read_tokens: 250,
                cache_creation_tokens: 50,
            }
        );
    }

    #[test]
    fn a_reader_started_mid_transcript_sums_only_the_lines_after_it() {
        // A Continue's transcript already holds the earlier runs' lines; the
        // run's reader starts where the file ended when the run launched.
        let start: usize = SESSION.lines().take(3).map(|line| line.len() + 1).sum();

        let usage = transcript_usage(&SESSION.as_bytes()[start..]);

        assert_eq!(
            usage,
            TranscriptUsage {
                turns: 2,
                input_tokens: 5,
                output_tokens: 27,
                cache_read_tokens: 310,
                cache_creation_tokens: 10,
            }
        );
    }

    #[test]
    fn an_empty_transcript_is_zeros() {
        assert_eq!(transcript_usage(&b""[..]), TranscriptUsage::default());
    }
}
