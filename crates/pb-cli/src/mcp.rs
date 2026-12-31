//! `patchbay mcp`: the operator's tools over MCP on stdio (D47): reads, and the
//! actions an owner takes (refused for an agent in a patch, except its
//! Conductor, which acts on its own patch and starts new ones: D53, and the main
//! Conductor, which acts on any: D56). Each tool is one daemon call; the result
//! is the daemon's JSON beside a short text Claude can quote, and that JSON
//! again as text for a host that forwards only `content`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use pb_client::{CallError, Client};
use pb_proto::{
    AnswerAction, AskAnswer, AskId, AskKind, AskList, DiffView, Empty, EventBody, FrameKind,
    Handoff, Method, PatchClose, PatchContinue, PatchDiff, PatchFollowUp, PatchId, PatchInterrupt,
    PatchList, PatchRename, PatchStart, PatchStarted, PatchStatus, PatchSummary, PatchView, RunKey,
    TerminalId, Topic, code,
};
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
use serde_json::{Map, Value, json};

use crate::{Failure, answer, naming, recording, show, workflow};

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
    #[serde(default)]
    #[schemars(with = "String")]
    patch: Option<String>,
}

/// `asks`' input: none.
#[derive(Deserialize, JsonSchema)]
struct AsksInput {}

/// `handoff`' input.
#[derive(Deserialize, JsonSchema)]
struct HandoffInput {
    /// A patch's name or a unique prefix of its id.
    #[serde(default)]
    #[schemars(with = "String")]
    patch: Option<String>,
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
    /// The repo's path. Without it: your patch's repo when you are a patch's
    /// Conductor, else the session's working directory.
    repo: Option<String>,
    /// The patch's name; a slug of the brief otherwise.
    name: Option<String>,
}

/// `continue`'s input.
#[derive(Deserialize, JsonSchema)]
struct ContinueInput {
    /// A patch's name or a unique prefix of its id.
    #[serde(default)]
    #[schemars(with = "String")]
    patch: Option<String>,
    /// The next message, sent in the same conversation.
    text: String,
}

/// `answer`'s input: the shapes of `patchbay answer`.
#[derive(Deserialize, JsonSchema)]
struct AnswerInput {
    /// The ask's id or a unique prefix of it.
    ask: String,
    /// The answer line, like `patchbay answer`'s: `continue`, `rerun`, `goto fix`,
    /// `close done keep -- reason`, `approve`, `changes …`, or the text of a reply.
    /// A permission ask is allowed or denied only through `choice`.
    line: Option<String>,
    /// A choice, for an ask that offers them (a permission: `allow`, `always`, `deny`).
    choice: Option<String>,
    /// Sent again after a refusal that said closing would lose unfinished work.
    #[serde(default)]
    confirm: bool,
}

/// `close`'s input.
#[derive(Deserialize, JsonSchema)]
struct CloseInput {
    /// A patch's name or a unique prefix of its id.
    #[serde(default)]
    #[schemars(with = "String")]
    patch: Option<String>,
    /// `done` or `dropped`.
    resolution: pb_proto::Resolution,
    /// `keep` the workdir, or `delete` it.
    cleanup: pb_proto::Cleanup,
    /// Sent again after a refusal that said closing would lose unfinished work.
    #[serde(default)]
    confirm: bool,
}

/// `diff`'s and `interrupt`'s input.
#[derive(Deserialize, JsonSchema)]
struct RunInput {
    /// A patch's name or a unique prefix of its id.
    #[serde(default)]
    #[schemars(with = "String")]
    patch: Option<String>,
    /// A run of the current phase, like `p1/prep#1`; all of it otherwise.
    #[serde(default)]
    #[schemars(with = "String")]
    run: Option<String>,
}

/// `recording`'s input.
#[derive(Deserialize, JsonSchema)]
struct RecordingInput {
    /// A patch's name or a unique prefix of its id.
    #[serde(default)]
    #[schemars(with = "String")]
    patch: Option<String>,
    /// The run whose terminal to read, like `p1/prep#1`.
    run: String,
}

/// `follow_up`'s input.
#[derive(Deserialize, JsonSchema)]
struct FollowUpInput {
    /// A patch's name or a unique prefix of its id.
    #[serde(default)]
    #[schemars(with = "String")]
    patch: Option<String>,
    /// A workflow's id in the repo's `.patchbay/workflows/`; a session otherwise.
    workflow: Option<String>,
    /// The next phase's first message.
    text: String,
}

/// `title`'s input.
#[derive(Deserialize, JsonSchema)]
struct TitleInput {
    /// The patch's title: 3 to 6 words.
    title: String,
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
        let service = Tools {
            conductor: Conductor::here(),
        }
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|error| error.to_string())?;
        service.waiting().await.map_err(|error| error.to_string())?;
        Ok(())
    })
}

struct Tools {
    /// Set when a Conductor runs this server.
    conductor: Option<Conductor>,
}

/// The Conductor this server runs in, from its environment.
#[derive(Clone)]
struct Conductor {
    /// The patch it is the Conductor of (D53); none for the main one (D56).
    patch: Option<String>,
    token: String,
    socket: PathBuf,
}

impl Conductor {
    /// Whether it is the main one, which acts on any patch.
    fn is_main(&self) -> bool {
        self.patch.is_none()
    }

    /// None outside a Conductor. A run's environment is a run's, whatever
    /// else it inherited.
    fn here() -> Option<Self> {
        if !inside_a_conductor() {
            return None;
        }
        let patch = match set("PATCHBAY_MAIN_CONDUCTOR") {
            Some(_) => None,
            None => set("PATCHBAY_CONDUCTOR"),
        };
        Some(Self {
            patch,
            token: set("PATCHBAY_TOKEN")?,
            socket: PathBuf::from(set("PATCHBAY_SOCKET")?),
        })
    }
}

/// The environment variable `name`, if it says anything.
fn set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions("Patchbay's patches and ask queue: read them, start patches, answer asks, continue, follow up, interrupt, pause, resume, close and reopen.")
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tool_list(
            self.conductor.as_ref(),
        )))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let arguments = request.arguments.unwrap_or_default();
        // pb-client blocks, and a connection per call survives a daemon restart.
        let conductor = self.conductor.clone();
        let done = tokio::task::spawn_blocking(move || {
            let mut client = connect(conductor.as_ref())?;
            call(&mut client, &name, arguments, conductor.as_ref())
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

/// What a patch's Conductor is told `start` does.
const CONDUCTORS_START: &str = "Starts a new patch on a brief, only when the person asks. The \
brief is all it gets: uncommitted work in your workdir is not carried over. To run a workflow \
on your own patch use `follow_up`.";

/// The tools, `title` only for a patch's Conductor. Elsewhere a tool that takes
/// a patch must be told which, and the main Conductor's `start` which repo.
fn tool_list(conductor: Option<&Conductor>) -> Vec<Tool> {
    let mut tools = vec![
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
            "continue",
            "Sends the next message to a finished patch, in the same conversation.",
            schema_for_type::<ContinueInput>(),
        ),
        Tool::new(
            "answer",
            "Answers an open ask.",
            schema_for_type::<AnswerInput>(),
        ),
        Tool::new("pause", "Pauses a patch.", schema_for_type::<PatchInput>()),
        Tool::new(
            "resume",
            "Resumes a patch.",
            schema_for_type::<PatchInput>(),
        ),
        Tool::new("close", "Closes a patch.", schema_for_type::<CloseInput>()),
        Tool::new(
            "reopen",
            "Reopens a patch.",
            schema_for_type::<PatchInput>(),
        ),
        Tool::new(
            "diff",
            "The changes of a patch's current phase, or of one of its runs.",
            schema_for_type::<RunInput>(),
        ),
        Tool::new(
            "recording",
            "The end of a run's terminal, as plain text.",
            schema_for_type::<RecordingInput>(),
        ),
        Tool::new(
            "interrupt",
            "Interrupts a patch's live run.",
            schema_for_type::<RunInput>(),
        ),
        Tool::new(
            "follow_up",
            "Starts a patch's next phase: how a workflow is run on a patch that exists.",
            schema_for_type::<FollowUpInput>(),
        ),
    ];
    if conductor.is_some_and(|conductor| conductor.patch.is_some()) {
        tools
            .iter_mut()
            .filter(|tool| tool.name == "start")
            .for_each(|tool| tool.description = Some(CONDUCTORS_START.into()));
        tools.push(Tool::new(
            "title",
            "Titles your patch in 3 to 6 words.",
            schema_for_type::<TitleInput>(),
        ));
        return tools;
    }
    tools.iter_mut().for_each(|tool| require(tool, "patch"));
    // Its own directory is in Patchbay's data folder, never a repo.
    if conductor.is_some() {
        tools
            .iter_mut()
            .filter(|tool| tool.name == "start")
            .for_each(|tool| require(tool, "repo"));
    }
    tools
}

/// Adds `field`, if the tool takes one, to what its input requires.
fn require(tool: &mut Tool, field: &str) {
    let mut schema = (*tool.input_schema).clone();
    if schema
        .get("properties")
        .and_then(|properties| properties.get(field))
        .is_none()
    {
        return;
    }
    let required = schema.entry("required").or_insert_with(|| json!([]));
    if let Some(required) = required.as_array_mut() {
        required.push(json!(field));
    }
    tool.input_schema = schema.into();
}

/// A connection to the daemon; a Conductor's says whose it is.
fn connect(conductor: Option<&Conductor>) -> Result<Client, String> {
    match conductor {
        Some(own) => Client::connect_to_as_worker(&own.socket, "patchbay-mcp", &own.token),
        None => Client::connect("patchbay-mcp"),
    }
    .map_err(|error| error.to_string())
}

/// Runs the tool `name` against the daemon; the message says why it can't.
fn call(
    client: &mut Client,
    name: &str,
    arguments: Map<String, Value>,
    conductor: Option<&Conductor>,
) -> Result<Answer, String> {
    if ACTIONS.contains(&name) && conductor.is_none() && inside_a_run() {
        return Err(format!(
            "`{name}` is refused: an agent in a patch can't act as the owner"
        ));
    }
    // A Conductor that names no patch means its own; the main one has none.
    let own = conductor.and_then(|conductor| conductor.patch.as_deref());
    let main = conductor.is_some_and(Conductor::is_main);
    let arguments = Value::Object(arguments);
    let patch_id = |client: &mut Client, word: Option<String>| {
        let word = word
            .as_deref()
            .or(own)
            .ok_or("bad arguments: missing field `patch`")?;
        patch_named(client, word)
    };
    match name {
        "patches" => patches(client, read(arguments)?),
        "patch" => {
            let input: PatchInput = read(arguments)?;
            let id = patch_id(client, input.patch)?;
            patch(client, id)
        }
        "asks" => asks(client),
        "handoff" => {
            let input: HandoffInput = read(arguments)?;
            let id = patch_id(client, input.patch)?;
            handoff(client, id, &input.run)
        }
        "start" => {
            let mut input: StartInput = read(arguments)?;
            if main && input.repo.is_none() {
                return Err("bad arguments: missing field `repo`".to_string());
            }
            if let Some(own) = own {
                input.repo = Some(conductors_repo(client, own, input.repo)?);
            }
            start(client, input)
        }
        "continue" => {
            let input: ContinueInput = read(arguments)?;
            let id = patch_id(client, input.patch)?;
            continue_patch(client, id, input.text, main)
        }
        "answer" => answer(client, read(arguments)?, main),
        "pause" | "resume" | "reopen" => {
            let input: PatchInput = read(arguments)?;
            let patch = patch_id(client, input.patch)?;
            let method = match name {
                "pause" => Method::PatchPause { patch },
                "resume" => Method::PatchResume { patch },
                _ => Method::PatchReopen { patch },
            };
            patch_action(client, patch, method, main)
        }
        "close" => {
            let input: CloseInput = read(arguments)?;
            let patch = patch_id(client, input.patch)?;
            let method = Method::PatchClose(PatchClose {
                patch,
                resolution: input.resolution,
                cleanup: input.cleanup,
                confirm: input.confirm,
            });
            patch_action(client, patch, method, main)
        }
        "diff" => {
            let input: RunInput = read(arguments)?;
            let patch = patch_id(client, input.patch)?;
            diff(client, patch, run_key(input.run)?)
        }
        "recording" => {
            let input: RecordingInput = read(arguments)?;
            let patch = patch_id(client, input.patch)?;
            recording(client, patch, &input.run)
        }
        "interrupt" => {
            let input: RunInput = read(arguments)?;
            let patch = patch_id(client, input.patch)?;
            interrupt(client, patch, run_key(input.run)?, main)
        }
        "follow_up" => {
            let input: FollowUpInput = read(arguments)?;
            let patch = patch_id(client, input.patch)?;
            follow_up(client, patch, input.workflow, input.text, conductor)
        }
        "title" => {
            let input: TitleInput = read(arguments)?;
            let Some(own) = own else {
                return Err(if main {
                    "the main Conductor can't rename a patch: that is the person's"
                } else {
                    "`title` is a Conductor's tool: rename with `patchbay rename`"
                }
                .to_string());
            };
            let patch = patch_named(client, own)?;
            let method = Method::PatchRename(PatchRename {
                patch,
                title: input.title,
            });
            patch_action(client, patch, method, main)
        }
        other => Err(format!(
            "no tool `{other}`; tools: patches, patch, asks, handoff, start, continue, answer, pause, resume, close, reopen, diff, recording, interrupt, follow_up{}",
            if own.is_some() { ", title" } else { "" }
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

fn patch(client: &mut Client, id: PatchId) -> Result<Answer, String> {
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

fn run_key(run: Option<String>) -> Result<Option<RunKey>, String> {
    run.map(|run| run.parse::<RunKey>().map_err(|error| error.to_string()))
        .transpose()
}

fn handoff(client: &mut Client, patch: PatchId, run: &str) -> Result<Answer, String> {
    let run = run.parse::<RunKey>().map_err(|error| error.to_string())?;
    let handoff: Handoff = client
        .call(Method::PatchHandoff { patch, run })
        .map_err(|e| e.to_string())?;
    Ok(Answer {
        text: handoff.text.clone(),
        json: json_of(&handoff)?,
    })
}

/// The id of the patch `word` names, as `patchbay answer` reads it.
fn patch_named(client: &mut Client, word: &str) -> Result<PatchId, String> {
    let list: PatchList = client.call(Method::PatchList).map_err(|e| e.to_string())?;
    naming::patch(&list.patches, word)
        .map(|patch| patch.id)
        .map_err(|not_one| not_one.0)
}

const ACTIONS: [&str; 10] = [
    "start",
    "continue",
    "answer",
    "pause",
    "resume",
    "close",
    "reopen",
    "interrupt",
    "follow_up",
    "title",
];

/// Whether this process is in a Conductor, a patch's or the main one. A run's
/// environment is a run's, whatever else it inherited.
pub(crate) fn inside_a_conductor() -> bool {
    set("PATCHBAY_RUN").is_none()
        && (set("PATCHBAY_CONDUCTOR").is_some() || set("PATCHBAY_MAIN_CONDUCTOR").is_some())
}

/// Whether an agent in a patch runs this server. Every run's env holds its
/// run key; until scopes (#301) a token too is only a sign that it is no operator.
pub(crate) fn inside_a_run() -> bool {
    ["PATCHBAY_RUN", "PATCHBAY_TOKEN"]
        .iter()
        .any(|name| set(name).is_some())
}

/// The repo a Conductor of the patch `own` starts a patch on. It runs in its
/// patch's worktree, so with no `given`, or one in that worktree, it means the
/// patch's repo: the workflow is then the repo's, not the branch's version.
fn conductors_repo(
    client: &mut Client,
    own: &str,
    given: Option<String>,
) -> Result<String, String> {
    let id = patch_named(client, own)?;
    let list: PatchList = client.call(Method::PatchList).map_err(|e| e.to_string())?;
    let row = list.patches.into_iter().find(|row| row.id == id);
    match (given, row) {
        (Some(given), Some(row)) if !is_checkout(Path::new(&given), Path::new(&row.workdir)) => {
            Ok(given)
        }
        (_, Some(row)) if !row.repo.is_empty() => Ok(row.repo),
        (Some(given), _) => Ok(given),
        (None, _) => Err("your patch names no repo: pass `repo`".to_string()),
    }
}

/// Whether the checkout `given` is in is `workdir`. A repo inside `workdir`, a
/// submodule say, is a checkout of its own.
fn is_checkout(given: &Path, workdir: &Path) -> bool {
    let (Ok(given), Ok(workdir)) = (given.canonicalize(), workdir.canonicalize()) else {
        return false;
    };
    given.ancestors().find(|at| at.join(".git").exists()) == Some(&workdir)
}

fn start(client: &mut Client, input: StartInput) -> Result<Answer, String> {
    let repo = match input.repo {
        Some(repo) => std::path::PathBuf::from(repo),
        None => {
            std::env::current_dir().map_err(|error| format!("no current directory: {error}"))?
        }
    };
    let repo = repo
        .canonicalize()
        .map_err(|error| format!("{}: {error}", repo.display()))?;
    let workflow = input
        .workflow
        .map(|named| workflow::source(&named, &repo))
        .transpose()?;
    let started: PatchStarted = client
        .call(Method::PatchStart(PatchStart {
            repo: repo.display().to_string(),
            workflow,
            brief: input.brief,
            name: input.name,
            branch: None,
            reuse_branch: false,
            autonomy: None,
        }))
        .map_err(|e| e.to_string())?;
    Ok(Answer {
        text: format!("started {}", started.patch),
        json: json_of(&started)?,
    })
}

fn continue_patch(
    client: &mut Client,
    patch: PatchId,
    text: String,
    main: bool,
) -> Result<Answer, String> {
    let method = Method::PatchContinue(PatchContinue { patch, text });
    let summary: PatchSummary = client.call(method).map_err(|error| {
        instead(client, &error, patch, "continue <text>", main)
            .unwrap_or_else(|| refusal(error, patch, main))
    })?;
    summary_answer(&summary)
}

fn answer(client: &mut Client, input: AnswerInput, main: bool) -> Result<Answer, String> {
    let patches: PatchList = client.call(Method::PatchList).map_err(|e| e.to_string())?;
    let asks: AskList = client.call(Method::AskList).map_err(|e| e.to_string())?;
    let open =
        naming::ask(&asks.asks, &patches.patches, &input.ask).map_err(|not_one| not_one.0)?;
    let repo = patches
        .patches
        .iter()
        .find(|patch| patch.id == open.patch)
        .map_or_else(std::path::PathBuf::default, |patch| {
            std::path::PathBuf::from(&patch.repo)
        });
    let answer = answer_of(open.id, open.kind, &input, &repo)?;
    // A paused patch takes the main Conductor's Close, so resuming is no help there.
    let closes = matches!(answer.action, Some(AnswerAction::Close { .. }));
    client
        .call::<Empty>(Method::AskAnswer(answer))
        .map_err(|error| {
            if main
                && !closes
                && is_invalid(&error)
                && has_status(client, open.patch, PatchStatus::Paused)
            {
                return RESUME_FIRST.to_string();
            }
            refusal(error, open.id, main)
        })?;
    Ok(Answer {
        text: format!("answered {}", open.id),
        json: json_of(&Empty {})?,
    })
}

/// A call on `patch` that answers with its row.
fn patch_action(
    client: &mut Client,
    patch: PatchId,
    method: Method,
    main: bool,
) -> Result<Answer, String> {
    let summary: PatchSummary = client
        .call(method)
        .map_err(|error| refusal(error, patch, main))?;
    summary_answer(&summary)
}

fn follow_up(
    client: &mut Client,
    patch: PatchId,
    named: Option<String>,
    text: String,
    conductor: Option<&Conductor>,
) -> Result<Answer, String> {
    let main = conductor.is_some_and(Conductor::is_main);
    let workflow = match named {
        Some(named) => {
            let list: PatchList = client.call(Method::PatchList).map_err(|e| e.to_string())?;
            let repo = list
                .patches
                .iter()
                .find(|row| row.id == patch)
                .map_or_else(PathBuf::default, |row| PathBuf::from(&row.repo));
            Some(workflow::source(&named, &repo)?)
        }
        None => None,
    };
    let method = Method::PatchFollowUp(PatchFollowUp {
        patch,
        workflow,
        text,
    });
    let summary: PatchSummary = client.call(method).map_err(|error| {
        // Some refusals are only the Conductor's: its own turn, a phase cap.
        // Text on a shell step is refused to the person too.
        let only_its = conductor.is_some()
            && is_invalid(&error)
            && !error.to_string().contains("takes no text");
        if let Some(told) = instead(client, &error, patch, "followup [workflow] -- <text>", main) {
            return told;
        }
        let reason = refusal(error, patch, main);
        let takes_it =
            has_status(client, patch, PatchStatus::Finished) || next_ask(client, patch).is_some();
        if !only_its || !takes_it {
            return reason;
        }
        format!(
            "{reason}\nthe person can start it themselves: \
             `patchbay answer {patch} followup [workflow] -- <text>`, or from the app"
        )
    })?;
    summary_answer(&summary)
}

const RESUME_FIRST: &str = "the patch is paused: call `resume` first, then this again";

/// For a message to a paused patch with no open `next` ask: resumed mid-run, it
/// takes one only when that run is done.
const RESUME_THEN_SEND: &str =
    "the patch is paused: call `resume` first, then send this once its phase has finished";

/// What the main Conductor does first when `patch` refused its next message:
/// resume it, or answer its open ask with `line`.
fn instead(
    client: &mut Client,
    error: &CallError,
    patch: PatchId,
    line: &str,
    main: bool,
) -> Option<String> {
    if !main || !is_invalid(error) {
        return None;
    }
    let ask = next_ask(client, patch);
    if has_status(client, patch, PatchStatus::Paused) {
        let told = ask.map_or(RESUME_THEN_SEND, |_| RESUME_FIRST);
        return Some(told.to_string());
    }
    let ask = ask?;
    Some(format!(
        "{error}\nit waits on ask {ask}: answer that with the `answer` tool, `line` as `{line}`"
    ))
}

fn is_invalid(error: &CallError) -> bool {
    matches!(error, CallError::Rpc(error) if error.code == code::INVALID_PARAMS)
}

/// `patch`'s open `next` ask, which takes a follow-up.
fn next_ask(client: &mut Client, patch: PatchId) -> Option<AskId> {
    let list: AskList = client.call(Method::AskList).ok()?;
    list.asks
        .iter()
        .find(|ask| ask.patch == patch && ask.kind == AskKind::Next)
        .map(|ask| ask.id)
}

fn has_status(client: &mut Client, patch: PatchId, status: PatchStatus) -> bool {
    client
        .call::<PatchList>(Method::PatchList)
        .is_ok_and(|list| {
            list.patches
                .iter()
                .any(|row| row.id == patch && row.status == status)
        })
}

fn interrupt(
    client: &mut Client,
    patch: PatchId,
    run: Option<RunKey>,
    main: bool,
) -> Result<Answer, String> {
    client
        .call::<Empty>(Method::PatchInterrupt(PatchInterrupt::new(patch, run)))
        .map_err(|error| refusal(error, patch, main))?;
    Ok(Answer {
        text: format!("interrupted {patch}"),
        json: json_of(&Empty {})?,
    })
}

fn diff(client: &mut Client, patch: PatchId, run: Option<RunKey>) -> Result<Answer, String> {
    let diff: DiffView = client
        .call(Method::PatchDiff(PatchDiff::new(patch, run)))
        .map_err(|e| e.to_string())?;
    let text = match &diff {
        diff if !diff.recorded => "no diff is recorded".to_string(),
        diff if diff.files.is_empty() => "no changes".to_string(),
        diff => diff.unified.clone(),
    };
    Ok(Answer {
        text,
        json: json_of(&diff)?,
    })
}

fn recording(client: &mut Client, patch: PatchId, run: &str) -> Result<Answer, String> {
    let run = run.parse::<RunKey>().map_err(|error| error.to_string())?;
    let view: PatchView = client
        .call(Method::PatchGet { patch })
        .map_err(|e| e.to_string())?;
    let terminal = view
        .steps
        .iter()
        .flat_map(|step| &step.runs)
        .find(|found| found.key == run)
        .and_then(|found| found.terminal)
        .ok_or_else(|| format!("run {run} has no terminal"))?;
    let (text, cut) = recording::plain_tail(&recorded(client, terminal)?);
    Ok(Answer {
        json: json!({"text": text, "cut": cut}),
        text,
    })
}

/// What `terminal` has recorded so far: its frames from the first, until it
/// ends, goes on live or says nothing for a moment.
fn recorded(client: &mut Client, terminal: TerminalId) -> Result<Vec<u8>, String> {
    const QUIET: Duration = Duration::from_millis(300);
    client
        .subscribe(vec![Topic::Terminal(terminal)])
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    while let Some(event) = client.next_event(QUIET).map_err(|e| e.to_string())? {
        let EventBody::Terminal(frame) = event.body else {
            continue;
        };
        if frame.live {
            break;
        }
        bytes.extend(BASE64.decode(&frame.bytes_b64).unwrap_or_default());
        // Escapes take room too: keep well more than what is shown.
        if bytes.len() > 32 * recording::KEPT {
            bytes.drain(..bytes.len() - 16 * recording::KEPT);
        }
        if matches!(frame.kind, Some(FrameKind::Exit { .. })) {
            break;
        }
    }
    Ok(bytes)
}

fn summary_answer(summary: &PatchSummary) -> Result<Answer, String> {
    Ok(Answer {
        text: show::status(&[summary]),
        json: json_of(summary)?,
    })
}

/// The daemon's reason; for unfinished work what closing would lose, and how
/// to go on: the main Conductor's `confirm` counts for nothing (D56).
fn refusal(error: CallError, subject: impl std::fmt::Display, main: bool) -> String {
    let CallError::Rpc(error) = error else {
        return error.to_string();
    };
    if error.code == code::ASK_CLOSED {
        return format!("{subject} is closed: it was answered already");
    }
    match error.data {
        Some(pb_proto::ErrorData::UnfinishedWork {
            changed,
            commits,
            tip,
            locked,
        }) if error.code == code::UNFINISHED_WORK => format!(
            "{}\nnothing changed; {}",
            answer::lost_text(&changed, commits, tip.as_deref(), locked.as_deref()),
            if main {
                "the main Conductor can't delete it: the person does, or close with `keep`"
            } else {
                "to delete anyway, call again with `confirm`: true"
            }
        ),
        _ => error.message,
    }
}

/// The answer `input` gives to the open ask `ask` of `kind`.
fn answer_of(
    ask: AskId,
    kind: AskKind,
    input: &AnswerInput,
    repo: &Path,
) -> Result<AskAnswer, String> {
    let mut answer = match &input.line {
        Some(line) => {
            answer::request(ask, kind, line, repo, input.confirm).map_err(Failure::into_message)?
        }
        None if input.choice.is_some() => AskAnswer {
            ask,
            choice: None,
            text: None,
            action: None,
            review: None,
            confirm: input.confirm,
        },
        None => return Err("answer needs a `line` or a `choice`".to_string()),
    };
    answer.choice.clone_from(&input.choice);
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_allows_a_permission_ask() {
        let input = AnswerInput {
            ask: "a".into(),
            line: None,
            choice: Some("allow".into()),
            confirm: false,
        };
        let ask: AskId =
            serde_json::from_value(Value::String("00000000-0000-0000-0000-000000000001".into()))
                .expect("an ask id");

        let answer = answer_of(ask, AskKind::Permission, &input, Path::new("/repo"));

        let answer = answer.expect("an answer");
        assert_eq!(answer.ask, ask);
        assert_eq!(answer.choice.as_deref(), Some("allow"));
        assert_eq!(answer.text, None);
    }
}
