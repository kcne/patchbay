//! What a session's transcript says it used (#382).

use std::io::BufRead;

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
pub fn transcript_usage(_reader: impl BufRead) -> TranscriptUsage {
    todo!()
}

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
                turns: 2,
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
    fn an_empty_transcript_is_zeros() {
        assert_eq!(transcript_usage(&b""[..]), TranscriptUsage::default());
    }
}
