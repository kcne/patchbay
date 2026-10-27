//! `patchbay mcp`: the operator's read tools over MCP on stdio (D47). Each
//! tool is one daemon call; the result is the daemon's JSON beside a short
//! text Claude can quote, and that JSON again as text for a host that forwards
//! only `content`.

use pb_client::Client;
use pb_proto::{AskList, Handoff, Method, PatchList, PatchStatus, PatchView, RunKey};
use rmcp::ServiceExt;
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{naming, show};

/// `patches`' input.
#[derive(Deserialize, JsonSchema)]
struct PatchesInput {
    /// Closed patches too; hidden by default.
    #[serde(default)]
    all: bool,
}

/// `patch`' input.
#[derive(Deserialize, JsonSchema)]
struct PatchInput {
    /// A patch's name or a unique prefix of its id.
    patch: String,
}

/// `asks`' input: none.
#[derive(Deserialize, JsonSchema)]
struct AsksInput {}

/// `handoff`' input.
#[derive(Deserialize, JsonSchema)]
struct HandoffInput {
    /// A patch's name or a unique prefix of its id.
    patch: String,
    /// The run whose handoff to read, like `p1/prep#1`.
    run: String,
}

/// `start`'s input.
#[derive(Deserialize, JsonSchema)]
struct StartInput {
    /// The issue or note the patch carries out.
    brief: String,
    /// A workflow's id in the repo's `.patchbay/workflows/`; one Claude Code session otherwise.
    workflow: Option<String>,
    /// The repo's path; the session's working directory otherwise.
    repo: Option<String>,
    /// The patch's name; a slug of the brief otherwise.
    name: Option<String>,
}

/// `answer`'s input: the shapes of `patchbay answer`.
#[derive(Deserialize, JsonSchema)]
struct AnswerInput {
    /// The ask's id or a unique prefix of it.
    ask: String,
    /// The answer line, like `patchbay answer`'s: `continue`, `rerun`, `goto fix`,
    /// `close done keep -- reason`, `approve`, `changes …`, or the text of a reply.
    line: Option<String>,
    /// A choice, for an ask that offers them (a permission: `allow`, `deny`).
    choice: Option<String>,
    /// Sent again after a refusal that said closing would lose unfinished work.
    #[serde(default)]
    confirm: bool,
}

/// `close`'s input.
#[derive(Deserialize, JsonSchema)]
struct CloseInput {
    /// A patch's name or a unique prefix of its id.
    patch: String,
    /// `done` or `dropped`.
    resolution: pb_proto::Resolution,
    /// `keep` the workdir, or `delete` it.
    cleanup: pb_proto::Cleanup,
    /// Sent again after a refusal that said closing would lose unfinished work.
    #[serde(default)]
    confirm: bool,
}

/// What a tool answers: the daemon's JSON, and a line or more of text.
struct Answer {
    json: Value,
    text: String,
}

/// Serves MCP on stdin and stdout until the host closes them.
pub(crate) fn run() -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let service = Tools
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|error| error.to_string())?;
        service.waiting().await.map_err(|error| error.to_string())?;
        Ok(())
    })
}

struct Tools;

impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions("Patchbay's patches and ask queue, read-only.")
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tool_list()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let arguments = request.arguments.unwrap_or_default();
        // pb-client blocks, and a connection per call survives a daemon restart.
        let done = tokio::task::spawn_blocking(move || {
            let mut client = Client::connect("patchbay-mcp").map_err(|e| e.to_string())?;
            call(&mut client, &name, arguments)
        })
        .await
        .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        let result = match done {
            Ok(answer) => {
                // The MCP spec: structured content SHOULD come as text too.
                let json = answer.json.to_string();
                let mut result = CallToolResult::success(vec![
                    ContentBlock::text(answer.text),
                    ContentBlock::text(json),
                ]);
                result.structured_content = Some(answer.json);
                result
            }
            // The tool ran and the answer is "no": Claude reads the message.
            Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
        };
        Ok(result.into())
    }
}

fn tool_list() -> Vec<Tool> {
    vec![
        Tool::new(
            "patches",
            "The patches and their status; closed ones only with `all`.",
            schema_for_type::<PatchesInput>(),
        ),
        Tool::new(
            "patch",
            "One patch with its steps, runs and asks.",
            schema_for_type::<PatchInput>(),
        ),
        Tool::new(
            "asks",
            "The open asks: what is waiting for the owner.",
            schema_for_type::<AsksInput>(),
        ),
        Tool::new(
            "handoff",
            "A run's handoff text.",
            schema_for_type::<HandoffInput>(),
        ),
        Tool::new(
            "start",
            "Starts a patch on a brief.",
            schema_for_type::<StartInput>(),
        ),
        Tool::new(
            "answer",
            "Answers an open ask.",
            schema_for_type::<AnswerInput>(),
        ),
        Tool::new("pause", "Pauses a patch.", schema_for_type::<PatchInput>()),
        Tool::new("resume", "Resumes a patch.", schema_for_type::<PatchInput>()),
        Tool::new(
            "close",
            "Closes a patch.",
            schema_for_type::<CloseInput>(),
        ),
        Tool::new("reopen", "Reopens a patch.", schema_for_type::<PatchInput>()),
    ]
}

/// Runs the tool `name` against the daemon; the message says why it can't.
fn call(client: &mut Client, name: &str, arguments: Map<String, Value>) -> Result<Answer, String> {
    let arguments = Value::Object(arguments);
    match name {
        "patches" => patches(client, read(arguments)?),
        "patch" => patch(client, read(arguments)?),
        "asks" => asks(client),
        "handoff" => handoff(client, read(arguments)?),
        "start" => start(client, read(arguments)?),
        "answer" => answer(client, read(arguments)?),
        "pause" | "resume" | "reopen" => todo!("{name}"),
        "close" => close(client, read(arguments)?),
        other => Err(format!(
            "no tool `{other}`; tools: patches, patch, asks, handoff, start, answer, pause, resume, close, reopen"
        )),
    }
}

fn read<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments).map_err(|error| format!("bad arguments: {error}"))
}

fn json_of<T: serde::Serialize>(value: &T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn patches(client: &mut Client, input: PatchesInput) -> Result<Answer, String> {
    let mut list: PatchList = client.call(Method::PatchList).map_err(|e| e.to_string())?;
    if !input.all {
        list.patches
            .retain(|patch| patch.status != PatchStatus::Closed);
    }
    let shown: Vec<_> = list.patches.iter().collect();
    Ok(Answer {
        text: show::status(&shown),
        json: json_of(&list)?,
    })
}

fn patch(client: &mut Client, input: PatchInput) -> Result<Answer, String> {
    let id = patch_named(client, &input.patch)?;
    let view: PatchView = client
        .call(Method::PatchGet { patch: id })
        .map_err(|e| e.to_string())?;
    let mut lines = vec![show::status(&[&view.summary])];
    for step in &view.steps {
        for run in &step.runs {
            lines.push(show::run(run));
        }
    }
    for ask in &view.asks {
        lines.push(show::ask(ask, &view.summary.name));
    }
    Ok(Answer {
        text: lines.join("\n"),
        json: json_of(&view)?,
    })
}

fn asks(client: &mut Client) -> Result<Answer, String> {
    let patches: PatchList = client.call(Method::PatchList).map_err(|e| e.to_string())?;
    let asks: AskList = client.call(Method::AskList).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    for ask in &asks.asks {
        let name = patches
            .patches
            .iter()
            .find(|patch| patch.id == ask.patch)
            .map_or_else(|| ask.patch.to_string(), |patch| patch.name.clone());
        lines.push(show::ask(ask, &name));
    }
    if lines.is_empty() {
        lines.push("no open asks".to_string());
    }
    Ok(Answer {
        text: lines.join("\n"),
        json: json_of(&asks)?,
    })
}

fn handoff(client: &mut Client, input: HandoffInput) -> Result<Answer, String> {
    let patch = patch_named(client, &input.patch)?;
    let run = input
        .run
        .parse::<RunKey>()
        .map_err(|error| error.to_string())?;
    let handoff: Handoff = client
        .call(Method::PatchHandoff { patch, run })
        .map_err(|e| e.to_string())?;
    Ok(Answer {
        text: handoff.text.clone(),
        json: json_of(&handoff)?,
    })
}

/// The id of the patch `word` names, as `patchbay answer` reads it.
fn patch_named(client: &mut Client, word: &str) -> Result<pb_proto::PatchId, String> {
    let list: PatchList = client.call(Method::PatchList).map_err(|e| e.to_string())?;
    naming::patch(&list.patches, word)
        .map(|patch| patch.id)
        .map_err(|not_one| not_one.0)
}

fn start(_client: &mut Client, _input: StartInput) -> Result<Answer, String> {
    todo!("start")
}

fn answer(_client: &mut Client, _input: AnswerInput) -> Result<Answer, String> {
    todo!("answer")
}

fn close(_client: &mut Client, _input: CloseInput) -> Result<Answer, String> {
    todo!("close")
}

/// The answer `input` gives to the open ask `ask` of `kind`.
fn answer_of(
    _ask: pb_proto::AskId,
    _kind: pb_proto::AskKind,
    _input: &AnswerInput,
    _repo: &std::path::Path,
) -> Result<pb_proto::AskAnswer, String> {
    todo!("answer_of")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_proto::{AskId, AskKind};
    use std::path::Path;

    #[test]
    fn answer_allows_a_permission_ask() {
        let input = AnswerInput {
            ask: "a".into(),
            line: None,
            choice: Some("allow".into()),
            confirm: false,
        };
        let ask: AskId = serde_json::from_value(Value::String(
            "00000000-0000-0000-0000-000000000001".into(),
        ))
        .expect("an ask id");

        let answer = answer_of(ask, AskKind::Permission, &input, Path::new("/repo"));

        let answer = answer.expect("an answer");
        assert_eq!(answer.ask, ask);
        assert_eq!(answer.choice.as_deref(), Some("allow"));
        assert_eq!(answer.text, None);
    }
}
