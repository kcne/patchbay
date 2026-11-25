//! `AskUserQuestion` and the tool hooks (#409): what `PreToolUse` and
//! `PostToolUse` say, and the reply that answers a question.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// `PreToolUse` input for `AskUserQuestion`: the tool's `tool_input`. Fields
/// Patchbay doesn't read are kept, since the reply hands them all back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionInput {
    /// The questions, in the order Claude asks them.
    pub questions: Vec<Question>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// One question and its options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    /// What is asked; also the answer's key in the reply.
    pub question: String,
    /// A short title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// What can be picked.
    pub options: Vec<QuestionOption>,
    /// Whether more than one option may be picked.
    #[serde(default)]
    pub multi_select: bool,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// One option of a [`Question`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    /// What is picked.
    pub label: String,
    /// What it means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// The questions of a `PreToolUse` hook's payload.
pub fn question_input(payload: &Value) -> Result<QuestionInput, serde_json::Error> {
    QuestionInput::deserialize(&payload["tool_input"])
}

/// The `PreToolUse` reply: allow with the questions and their answers, one
/// answer per question in order.
pub fn question_reply(input: &QuestionInput, answers: &[String]) -> Value {
    let answers: Map<String, Value> = input
        .questions
        .iter()
        .zip(answers)
        .map(|(question, answer)| (question.question.clone(), json!(answer)))
        .collect();
    let mut updated = json!(input);
    updated["answers"] = Value::Object(answers);
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "allow",
        "updatedInput": updated,
    }})
}

/// The ask's text for one question: its header and question, then a line per
/// option with what it means.
pub fn question_text(question: &Question) -> String {
    let mut text = match &question.header {
        Some(header) => format!("{header}: {}", question.question),
        None => question.question.clone(),
    };
    for option in &question.options {
        text.push('\n');
        text.push_str(&option.label);
        if let Some(description) = &option.description {
            text.push_str(": ");
            text.push_str(description);
        }
    }
    text
}

/// `PostToolUse` / `PostToolUseFailure` input: the tool and its input.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToolRanInput {
    /// The tool that ran.
    pub tool_name: String,
    /// What it was called with.
    pub tool_input: Value,
}
