//! What a session's transcript says: what it used (#382), where a person or
//! Patchbay interrupted it (#410), and how its turns begin and end (#450).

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

/// The interrupt a transcript line tells of. A sidechain's is not the run's
/// turn.
fn interrupt_of(line: &[u8]) -> Option<TranscriptInterrupt> {
    let entry: Value = serde_json::from_slice(line).ok()?;
    if entry["type"] != "user" || entry["isSidechain"] == true {
        return None;
    }
    Some(TranscriptInterrupt {
        for_tool_use: interrupted_for_tool_use(&entry)?,
        at: entry["timestamp"].as_str()?.parse().ok()?,
    })
}

/// Whether an interrupt cut a tool use off; None when the `user` line `entry`
/// is no interrupt. One is a single text block with Claude Code's own phrase; a
/// prompt a person typed is a string.
fn interrupted_for_tool_use(entry: &Value) -> Option<bool> {
    let [block] = entry["message"]["content"].as_array()?.as_slice() else {
        return None;
    };
    match block["text"].as_str()? {
        "[Request interrupted by user]" => Some(false),
        "[Request interrupted by user for tool use]" => Some(true),
        _ => None,
    }
}

/// A line that tells of the session's turns.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnLine {
    /// When Claude Code wrote the line.
    pub at: Timestamp,
    /// What it tells.
    pub step: TurnStep,
}

/// What a line tells of the session's turns.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStep {
    /// The messages that wait changed.
    Queue(QueueStep),
    /// What a turn answers: it began. The one sign that a message which left
    /// the queue got its turn.
    Began,
    /// The model replied, so the turn goes on: a [`Blocked`] before it is
    /// spent, even if no [`StopsRan`] followed.
    ///
    /// [`Blocked`]: TurnStep::Blocked
    /// [`StopsRan`]: TurnStep::StopsRan
    Replied,
    /// A `Stop` hook blocked: the turn goes on once all of them have run.
    Blocked,
    /// All `Stop` hooks have run. The turn is over, unless one [`Blocked`].
    ///
    /// [`Blocked`]: TurnStep::Blocked
    StopsRan,
    /// All `Stop` hooks have run, and one gave the turn more to go on with.
    GoesOn,
    /// The turn is over, whatever its hooks said.
    Over,
    /// A command Claude Code ran itself printed what came of it. A skill that
    /// runs in a forked context ends its turn with this and nothing else: no
    /// summary of its `Stop` hooks, no duration.
    CommandOutput,
    /// An API error ended the turn.
    Failed,
    /// An interrupt ended the turn.
    Interrupted,
    /// A `UserPromptSubmit` hook refused a message: it gets no turn. It can
    /// stand here before Patchbay's own hook tells of that message.
    Refused,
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
        let text = content.unwrap_or_default();
        if is_notification(text) {
            Self::Notification
        } else if is_slash_command(text) {
            Self::SlashCommand
        } else {
            Self::Message
        }
    }
}

/// What the whole lines of `reader` tell of the session's turns, in its order.
///
/// Go by that order, never by the times. Claude Code writes a turn's lines
/// one after the other, but the queue's at once: a `dequeue` can stand before
/// the lines that end the turn before it, with an earlier time or a later one.
/// Those always stand before the next turn's [`TurnStep::Began`].
pub fn transcript_turns(reader: impl BufRead) -> Vec<TurnLine> {
    reader
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| turn_line_of(&line))
        .collect()
}

/// What a transcript line tells. A line cut mid-write doesn't parse, and a
/// sidechain's isn't the session's turn.
fn turn_line_of(line: &[u8]) -> Option<TurnLine> {
    let entry: Value = serde_json::from_slice(line).ok()?;
    if entry["isSidechain"] == true {
        return None;
    }
    let step = match entry["type"].as_str()? {
        "queue-operation" => TurnStep::Queue(queue_step_of(&entry)?),
        "user" => user_step_of(&entry)?,
        "assistant" if entry["isApiErrorMessage"] == true => TurnStep::Failed,
        // "<synthetic>" are Claude Code's own words.
        "assistant" if entry["message"]["model"].as_str()? != "<synthetic>" => TurnStep::Replied,
        "system" => system_step_of(&entry)?,
        _ => return None,
    };
    Some(TurnLine {
        at: entry["timestamp"].as_str()?.parse().ok()?,
        step,
    })
}

fn queue_step_of(entry: &Value) -> Option<QueueStep> {
    let queued = Queued::of(entry["content"].as_str());
    Some(match entry["operation"].as_str()? {
        "enqueue" => QueueStep::Queued(queued),
        "remove" => QueueStep::TakenIn(queued),
        "dequeue" => QueueStep::OwnTurn,
        // Any other takes messages back out.
        _ => QueueStep::Emptied,
    })
}

/// A tool's result is a `user` line too, and tells nothing of the turn.
fn user_step_of(entry: &Value) -> Option<TurnStep> {
    if !entry["hookFeedback"].is_null() {
        return (entry["hookFeedback"]["event"] == "Stop").then_some(TurnStep::Blocked);
    }
    if interrupted_for_tool_use(entry).is_some() {
        return Some(TurnStep::Interrupted);
    }
    let result = entry["message"]["content"]
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result"));
    (!result).then_some(TurnStep::Began)
}

/// Why the last message that a `UserPromptSubmit` hook refused in the whole
/// lines of `reader` was, in the hook's words.
pub fn transcript_refusal(reader: impl BufRead) -> Option<String> {
    reader
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| {
            let entry: Value = serde_json::from_slice(&line).ok()?;
            let reason = entry["promptSubmitEnding"]["ending"]["reason"].as_str()?;
            Some(reason.trim().to_string())
        })
        .last()
}

/// The prompts that the cron jobs and `/loop` wakeups made in the whole lines of
/// `reader` will submit, each as if the person had typed it.
pub fn transcript_scheduled(reader: impl BufRead) -> Vec<String> {
    reader
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice::<Value>(&line).ok())
        .filter(|entry| entry["type"] == "assistant")
        .flat_map(|entry| scheduled_by(&entry))
        .collect()
}

/// What the tool calls of the `assistant` line `entry` scheduled.
fn scheduled_by(entry: &Value) -> Vec<String> {
    let blocks = entry["message"]["content"].as_array();
    blocks
        .into_iter()
        .flatten()
        .filter(|block| {
            block["type"] == "tool_use"
                && matches!(
                    block["name"].as_str(),
                    Some("CronCreate" | "ScheduleWakeup")
                )
        })
        .filter_map(|block| block["input"]["prompt"].as_str())
        .map(str::to_string)
        .collect()
}

fn system_step_of(entry: &Value) -> Option<TurnStep> {
    // `blocked_by_hook`, or `stopped_by_hook` for its `"continue": false`.
    if entry["promptSubmitEnding"]["ending"].is_object() {
        return Some(TurnStep::Refused);
    }
    let more = entry["hookAdditionalContext"]
        .as_array()
        .is_some_and(|context| !context.is_empty());
    match entry["subtype"].as_str()? {
        "stop_hook_summary" if entry["preventedContinuation"] == true => Some(TurnStep::Over),
        "stop_hook_summary" if more => Some(TurnStep::GoesOn),
        "stop_hook_summary" => Some(TurnStep::StopsRan),
        // Not every turn that is over has one.
        "turn_duration" => Some(TurnStep::Over),
        "local_command"
            if entry["content"]
                .as_str()
                .is_some_and(|text| text.starts_with("<local-command-std")) =>
        {
            Some(TurnStep::CommandOutput)
        }
        // `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP` in a row is all a hook gets.
        "informational"
            if entry["content"]
                .as_str()
                .is_some_and(|text| text.starts_with("A hook blocked the turn from ending")) =>
        {
            Some(TurnStep::Over)
        }
        _ => None,
    }
}

/// Whether the whole lines of `reader` show a turn: a message the session got,
/// or a reply of its model's. What Claude Code writes on its own as it resumes
/// a session is neither.
pub fn transcript_began_turn(reader: impl BufRead) -> bool {
    reader
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice::<Value>(&line).ok())
        .any(|entry| began_turn(&entry))
}

fn began_turn(entry: &Value) -> bool {
    if entry["isSidechain"] == true || entry["isMeta"] == true {
        return false;
    }
    match entry["type"].as_str() {
        // "No response requested.", written on a resume, is no model's.
        Some("assistant") => entry["message"]["model"] != "<synthetic>",
        Some("user") => {
            let task = entry["message"]["content"]
                .as_str()
                .is_some_and(is_notification);
            !task && user_step_of(entry) == Some(TurnStep::Began)
        }
        _ => false,
    }
}

/// Whether `prompt` is Claude Code telling itself that a background task
/// ended: it starts a turn with it, and fires `UserPromptSubmit`, though
/// nobody sent anything.
pub fn is_notification(prompt: &str) -> bool {
    prompt.trim_start().starts_with("<task-notification>")
}

/// Whether `prompt` is a tick of a `/loop` that named no prompt of its own:
/// Claude Code schedules a name like `<<autonomous-loop>>` for it, and submits
/// these instructions in its place, as if the person had typed them.
pub fn is_loop_tick(prompt: &str) -> bool {
    ["# Autonomous loop ", "# /loop tick "]
        .iter()
        .any(|heading| prompt.starts_with(heading))
}

/// Whether `prompt` is another Claude session's message, a notice about one,
/// or Claude Code going on after a usage limit: it submits these as prompts
/// too, though nobody typed. The words are 2.1.358's.
pub fn is_sent_by_no_person(prompt: &str) -> bool {
    [
        "<cross-session-message",
        "[Cross-session idle notice]",
        "[Cross-session delivery notice]",
        "Your claude.ai usage limit has reset.",
    ]
    .iter()
    .any(|start| prompt.starts_with(start))
}

/// Whether `prompt` is a slash command. One that Claude Code runs itself, as
/// `/model`, fires no `UserPromptSubmit`, and may open a dialog.
pub fn is_slash_command(prompt: &str) -> bool {
    // A path has a second slash in its first word; a command hasn't.
    prompt
        .trim_start()
        .strip_prefix('/')
        .and_then(|rest| rest.split_whitespace().next())
        .is_some_and(|name| !name.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    fn steps(transcript: &str) -> Vec<TurnStep> {
        transcript_turns(transcript.as_bytes())
            .into_iter()
            .map(|line| line.step)
            .collect()
    }

    /// One line with `fields`, as the only line of a transcript.
    fn step(mut fields: Value) -> Option<TurnStep> {
        fields["timestamp"] = "2026-12-24T10:00:00Z".into();
        steps(&format!("{fields}\n")).first().copied()
    }

    // The lines 2.1.358 writes around the end of a turn.

    #[test]
    fn a_commands_output_is_a_step_of_the_turn() {
        for content in [
            "<local-command-stdout>Done.</local-command-stdout>",
            "<local-command-stderr>No.</local-command-stderr>",
        ] {
            assert_eq!(
                step(json!({"type": "system", "subtype": "local_command", "content": content})),
                Some(TurnStep::CommandOutput)
            );
        }
        // The line that names the command says nothing of its end.
        let named = json!({"type": "system", "subtype": "local_command",
            "content": "<command-name>/cost</command-name>"});
        assert_eq!(step(named), None);
    }

    #[test]
    fn a_transcript_tells_whether_the_stop_hooks_let_the_turn_end() {
        let summary = |errors: Value, context: Value, prevented: bool| {
            step(
                json!({"type": "system", "subtype": "stop_hook_summary", "hookCount": 2,
                "hookErrors": errors, "hookAdditionalContext": context,
                "preventedContinuation": prevented}),
            )
        };

        let blocked = json!({"type": "user", "isMeta": true,
            "message": {"role": "user", "content": "Stop hook feedback:\ntests fail"},
            "hookFeedback": {"event": "Stop", "text_at": 20}});
        assert_eq!(step(blocked), Some(TurnStep::Blocked));
        // A hook that failed without blocking has an error there too.
        for errors in [json!([]), json!(["it failed"])] {
            assert_eq!(summary(errors, json!([]), false), Some(TurnStep::StopsRan));
        }
        assert_eq!(
            summary(json!([]), json!(["note this"]), false),
            Some(TurnStep::GoesOn)
        );
        assert_eq!(
            summary(json!([]), json!(["note this"]), true),
            Some(TurnStep::Over)
        );
        assert_eq!(
            step(json!({"type": "system", "subtype": "turn_duration", "durationMs": 9})),
            Some(TurnStep::Over)
        );
        assert_eq!(
            step(json!({"type": "system", "subtype": "informational",
                "content": "A hook blocked the turn from ending 9 consecutive times\u{2014}overriding and ending turn."})),
            Some(TurnStep::Over)
        );
        assert_eq!(
            step(json!({"type": "system", "subtype": "informational", "content": "Hi"})),
            None
        );
    }

    #[test]
    fn a_transcript_tells_that_a_hook_refused_a_message_and_why() {
        let refused = |kind: &str, reason: &str| {
            json!({"type": "system", "subtype": "informational",
                "content": "UserPromptSubmit operation blocked by hook",
                "timestamp": "2026-12-24T10:00:00Z",
                "promptSubmitEnding": {"ending": {"kind": kind, "reason": reason}}})
        };
        for kind in ["blocked_by_hook", "stopped_by_hook"] {
            assert_eq!(step(refused(kind, "no")), Some(TurnStep::Refused));
        }

        let lines = format!(
            "{}\n{}\n{{}}\n",
            refused("blocked_by_hook", "no secrets"),
            refused("stopped_by_hook", "enough\n")
        );
        assert_eq!(
            transcript_refusal(lines.as_bytes()),
            Some("enough".to_string())
        );
        assert_eq!(transcript_refusal(SESSION.as_bytes()), None);
    }

    #[test]
    fn a_transcript_tells_where_a_turn_began_failed_and_was_interrupted() {
        let user = |content: Value| json!({"type": "user", "message": {"content": content}});
        let text = |text: &str| json!([{"type": "text", "text": text}]);

        assert_eq!(step(user("do it".into())), Some(TurnStep::Began));
        assert_eq!(step(user(text("do it"))), Some(TurnStep::Began));
        assert_eq!(
            step(user(text("[Request interrupted by user]"))),
            Some(TurnStep::Interrupted)
        );
        assert_eq!(
            step(user(json!([{"type": "tool_result", "content": "ok"}]))),
            None
        );
        let mut other_hook = user("feedback".into());
        other_hook["hookFeedback"] = json!({"event": "PostToolUse"});
        assert_eq!(step(other_hook), None);

        let mut failed = json!({"type": "assistant", "isApiErrorMessage": true});
        assert_eq!(step(failed.clone()), Some(TurnStep::Failed));
        failed["isSidechain"] = true.into();
        assert_eq!(step(failed), None);
        assert_eq!(step(json!({"type": "assistant"})), None);
    }

    #[test]
    fn a_transcript_tells_of_a_models_reply() {
        let reply = |model: &str| json!({"type": "assistant", "message": {"model": model}});

        assert_eq!(step(reply("claude-opus-4-1")), Some(TurnStep::Replied));
        // Claude Code's own words, as on a resume.
        assert_eq!(step(reply("<synthetic>")), None);
        let mut failed = reply("claude-opus-4-1");
        failed["isApiErrorMessage"] = true.into();
        assert_eq!(step(failed), Some(TurnStep::Failed));
        let mut sidechain = reply("claude-opus-4-1");
        sidechain["isSidechain"] = true.into();
        assert_eq!(step(sidechain), None);
    }

    #[test]
    fn a_transcript_tells_what_became_of_queued_messages() {
        let told: Vec<QueueStep> = steps(QUEUE)
            .into_iter()
            .filter_map(|step| match step {
                TurnStep::Queue(step) => Some(step),
                _ => None,
            })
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

    #[test]
    fn transcript_scheduled_finds_what_cron_jobs_and_wakeups_will_submit() {
        let call = |name: &str, prompt: &str| {
            serde_json::json!({"type": "assistant", "message": {"id": "m", "content": [
                {"type": "text", "text": "ok"},
                {"type": "tool_use", "id": "t", "name": name, "input": {"prompt": prompt}},
            ]}})
        };
        let typed = serde_json::json!({"type": "user", "message": {"content": "say PING"}});
        let transcript = format!(
            "{typed}\n{}\nnot json\n{}\n{}\n",
            call("CronCreate", "say PING"),
            call("ScheduleWakeup", "/loop check it"),
            call("Agent", "look around"),
        );

        let found = transcript_scheduled(transcript.as_bytes());

        assert_eq!(found, ["say PING", "/loop check it"]);
    }

    fn began(entries: &[Value]) -> bool {
        let lines: String = entries.iter().map(|entry| format!("{entry}\n")).collect();
        transcript_began_turn(lines.as_bytes())
    }

    #[test]
    fn what_a_resume_writes_on_its_own_is_no_turn() {
        let interrupted = json!({"type": "user", "message": {"role": "user",
            "content": [{"type": "tool_result", "content": "[Tool call interrupted]"}]}});
        let synthetic = json!({"type": "assistant",
            "message": {"model": "<synthetic>", "content": "No response requested."}});
        let task = json!({"type": "user", "message": {"role": "user",
            "content": "<task-notification>\n<task-id>b</task-id>"}});
        let meta = json!({"type": "user", "isMeta": true,
            "message": {"role": "user", "content": "Caveat"}});

        assert!(!began(&[interrupted, synthetic, task, meta]));
    }

    #[test]
    fn a_message_or_a_models_reply_is_a_turn() {
        let message = json!({"type": "user", "message": {"role": "user", "content": "go on"}});
        let reply = json!({"type": "assistant",
            "message": {"model": "claude-sonnet-5-6", "content": []}});

        assert!(began(&[message]));
        assert!(began(&[reply]));
    }
}
