//! What a session's transcript says: what it used (#382) and where a person
//! or Patchbay interrupted it (#410).

use std::collections::HashMap;
use std::io::BufRead;

use jiff::Timestamp;
use serde_json::Value;

/// What a session's transcript says it used: the `done` frame's turns and tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TranscriptUsage {
    /// Assistant messages, one per API call.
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
/// A turn is an assistant message, as the headless `done` frame's
/// `num_turns` counts one per API call; a sidechain's lines don't count.
/// Claude Code writes one line per content block, each repeating its
/// message's `usage`, so tokens count once per message id (the last line's
/// `usage` wins). A line that does not parse, such as the last of a
/// transcript cut mid-write, is skipped.
///
/// The reader must start where the run began: `--resume` appends to the
/// session's transcript and a fork copies its history, so a Continue's file
/// already holds the earlier runs' lines. The caller seeks to the file's
/// length at the run's launch.
pub fn transcript_usage(reader: impl BufRead) -> TranscriptUsage {
    let mut by_message: HashMap<String, Value> = HashMap::new();
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if entry["isSidechain"] == true {
            continue;
        }
        if entry["type"] == "assistant"
            && let Some(id) = entry["message"]["id"].as_str()
        {
            by_message.insert(id.to_string(), entry["message"]["usage"].clone());
        }
    }
    let sum = |field: &str| -> u64 {
        by_message
            .values()
            .map(|usage| usage[field].as_u64().unwrap_or(0))
            .sum()
    };
    TranscriptUsage {
        turns: u32::try_from(by_message.len()).unwrap_or(u32::MAX),
        input_tokens: sum("input_tokens"),
        output_tokens: sum("output_tokens"),
        cache_read_tokens: sum("cache_read_input_tokens"),
        cache_creation_tokens: sum("cache_creation_input_tokens"),
    }
}

/// One interrupt the transcript tells of.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptInterrupt {
    /// When Claude Code wrote the line.
    pub at: Timestamp,
    /// It cut a tool use off: a No or Esc at a permission prompt.
    pub for_tool_use: bool,
}

/// The interrupts in the whole lines of `reader`, oldest first.
pub fn transcript_interrupts(mut reader: impl BufRead) -> Vec<TranscriptInterrupt> {
    let mut found = Vec::new();
    let mut line = Vec::new();
    // A line with no newline yet is still being written.
    while reader
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
        && line.ends_with(b"\n")
    {
        found.extend(interrupt_of(&line));
        line.clear();
    }
    found
}

/// The interrupt a transcript line tells of: a `user` line whose one text
/// block is Claude Code's own phrase. A prompt a person typed is a string,
/// and a sidechain's interrupt is not the run's turn.
fn interrupt_of(line: &[u8]) -> Option<TranscriptInterrupt> {
    let entry: Value = serde_json::from_slice(line).ok()?;
    if entry["type"] != "user" || entry["isSidechain"] == true {
        return None;
    }
    let [block] = entry["message"]["content"].as_array()?.as_slice() else {
        return None;
    };
    let for_tool_use = match block["text"].as_str()? {
        "[Request interrupted by user]" => false,
        "[Request interrupted by user for tool use]" => true,
        _ => return None,
    };
    Some(TranscriptInterrupt {
        at: entry["timestamp"].as_str()?.parse().ok()?,
        for_tool_use,
    })
}

/// A change to the messages that wait while Claude Code is in a turn.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueChange {
    /// When Claude Code wrote the line.
    pub at: Timestamp,
    /// What happened.
    pub step: QueueStep,
}

/// What happened to the messages that wait.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueStep {
    /// One waits.
    Queued(Queued),
    /// The turn under way took one in.
    TakenIn(Queued),
    /// The one that waited longest left the queue once the turn before it was
    /// over. Several that waited are answered in one turn, with a line each. A
    /// slash command that Claude Code runs itself, as `/compact`, takes no
    /// turn at all.
    OwnTurn,
    /// None waits any more, as when they go back into the input box.
    Emptied,
}

/// What waits.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queued {
    /// A message. Its `UserPromptSubmit` came as it was sent.
    Message,
    /// A slash command. Its `UserPromptSubmit` comes only once it left the
    /// queue, and only if it is a prompt for the model.
    SlashCommand,
    /// A background task ended, which nobody sent.
    Notification,
}

impl Queued {
    /// A line with no `content` is a message.
    fn of(content: Option<&str>) -> Self {
        let text = content.unwrap_or_default().trim_start();
        // A path has a second slash in its first word; a command hasn't.
        let command = text
            .strip_prefix('/')
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|name| !name.contains('/'));
        if is_notification(text) {
            Self::Notification
        } else if command {
            Self::SlashCommand
        } else {
            Self::Message
        }
    }
}

/// The queue's changes in the whole lines of `reader`, as they stand in it.
/// Their times tell the order: Claude Code writes a `dequeue` before the line
/// of the interrupt that came first.
pub fn transcript_queue(reader: impl BufRead) -> Vec<QueueChange> {
    reader
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| queue_change_of(&line))
        .collect()
}

/// The change a transcript line tells of. A line cut mid-write doesn't parse.
fn queue_change_of(line: &[u8]) -> Option<QueueChange> {
    let entry: Value = serde_json::from_slice(line).ok()?;
    if entry["type"] != "queue-operation" {
        return None;
    }
    let queued = Queued::of(entry["content"].as_str());
    let step = match entry["operation"].as_str()? {
        "enqueue" => QueueStep::Queued(queued),
        "remove" => QueueStep::TakenIn(queued),
        "dequeue" => QueueStep::OwnTurn,
        // Any other takes messages back out.
        _ => QueueStep::Emptied,
    };
    Some(QueueChange {
        at: entry["timestamp"].as_str()?.parse().ok()?,
        step,
    })
}

/// Whether `prompt` is Claude Code telling itself that a background task
/// ended: it starts a turn with it, and fires `UserPromptSubmit`, though
/// nobody sent anything.
pub fn is_notification(prompt: &str) -> bool {
    prompt.trim_start().starts_with("<task-notification>")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines as 2.1.357 writes them: a message taken into the turn under way,
    /// one that got its own, and a background task's notification.
    const QUEUE: &str = concat!(
        r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-23T10:00:00Z","sessionId":"s","content":"also this"}"#,
        "\n",
        r#"{"type":"queue-operation","operation":"remove","timestamp":"2026-12-23T10:00:01Z","sessionId":"s","content":"also this"}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":"enqueue"},"timestamp":"2026-12-23T10:00:01Z"}"#,
        "\n",
        r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-23T10:00:02Z","sessionId":"s","content":"<task-notification>\n<task-id>b</task-id>"}"#,
        "\n",
        r#"{"type":"queue-operation","operation":"dequeue","timestamp":"2026-12-23T10:00:03Z","sessionId":"s"}"#,
        "\n",
        r#"{"type":"queue-operation","operation":"popAll","timestamp":"2026-12-23T10:00:04Z","sessionId":"s"}"#,
        "\n",
        r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-12-23T10:00:05Z""#,
    );

    #[test]
    fn a_transcript_tells_what_became_of_queued_messages() {
        let told: Vec<QueueStep> = transcript_queue(QUEUE.as_bytes())
            .into_iter()
            .map(|change| change.step)
            .collect();

        assert_eq!(
            told,
            [
                QueueStep::Queued(Queued::Message),
                QueueStep::TakenIn(Queued::Message),
                QueueStep::Queued(Queued::Notification),
                QueueStep::OwnTurn,
                QueueStep::Emptied,
            ]
        );
    }

    #[test]
    fn a_slash_command_is_told_from_a_message() {
        for command in ["/compact", "/export x.txt", "/plugin:tidy up"] {
            assert_eq!(Queued::of(Some(command)), Queued::SlashCommand, "{command}");
        }
        for message in ["also this", "/tmp/a.txt is wrong", "a /compact", "/", ""] {
            assert_eq!(Queued::of(Some(message)), Queued::Message, "{message}");
        }
        assert_eq!(Queued::of(None), Queued::Message);
    }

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

    const INTERRUPTED: &str =
        include_str!("../../tests/fixtures/claude-code/2.1.296/transcript-interrupted.json");
    const INTERRUPTED_FOR_TOOL_USE: &str = include_str!(
        "../../tests/fixtures/claude-code/2.1.296/transcript-interrupted-for-tool-use.json"
    );

    /// A fixture as the one transcript line it is.
    fn line(fixture: &str) -> String {
        let value: Value = serde_json::from_str(fixture).expect("a JSON fixture");
        format!("{value}\n")
    }

    fn at(time: &str) -> Timestamp {
        time.parse().expect("a timestamp")
    }

    #[test]
    fn transcript_interrupts_finds_both_fixture_lines() {
        let transcript = format!("{}{}", line(INTERRUPTED_FOR_TOOL_USE), line(INTERRUPTED));

        let found = transcript_interrupts(transcript.as_bytes());

        assert_eq!(
            found,
            [
                TranscriptInterrupt {
                    at: at("2026-10-10T22:06:28.115Z"),
                    for_tool_use: true,
                },
                TranscriptInterrupt {
                    at: at("2026-10-10T22:10:20.581Z"),
                    for_tool_use: false,
                },
            ]
        );
    }

    #[test]
    fn transcript_interrupts_skips_what_is_no_interrupt() {
        let mut sidechain: Value = serde_json::from_str(INTERRUPTED).expect("a JSON fixture");
        sidechain["isSidechain"] = true.into();
        let prompt = serde_json::json!({"type": "user", "timestamp": "2026-10-10T22:00:00Z",
            "message": {"role": "user", "content": [{"type": "text", "text": "carry on"}]}});
        let typed = serde_json::json!({"type": "user", "timestamp": "2026-10-10T22:00:00Z",
            "message": {"role": "user", "content": "[Request interrupted by user]"}});
        let quoted = serde_json::json!({"type": "assistant", "timestamp": "2026-10-10T22:00:00Z",
            "message": {"id": "m", "content":
                [{"type": "text", "text": "[Request interrupted by user]"}]}});
        let cut = line(INTERRUPTED);
        let cut = cut.trim_end();
        let transcript = format!("{sidechain}\n{prompt}\n{typed}\n{quoted}\nnot json\n{cut}");

        let found = transcript_interrupts(transcript.as_bytes());

        assert_eq!(found, []);
    }
}
