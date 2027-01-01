//! The run's generated `--settings` file and the hook payloads it routes to
//! `patchbay hook` (#216).

use std::path::{Path, PathBuf};

use pb_core::{PermissionRule, Permissions, StepMode};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// What the run's settings file holds.
#[derive(Debug, Clone, Copy)]
pub struct RunSettings<'a> {
    /// The absolute `patchbay` binary the hooks call; `None` renders no hooks.
    pub patchbay: Option<&'a Path>,
    /// The step's rules.
    pub permissions: Option<&'a Permissions>,
    /// Whether the run is a session in a terminal.
    pub mode: StepMode,
}

/// The JSON of a run's `--settings` file.
///
/// Claude Code merges these rules with the user's own and the project's, deny
/// before ask before allow across all of them, so a rule of the user's can beat
/// a step's `allow` (D49). The file is per run, written fresh at each launch.
pub fn settings(input: &RunSettings<'_>) -> Value {
    let mut file = Map::new();
    if let Some(patchbay) = input.patchbay {
        let pb = shell_quoted(&patchbay.to_string_lossy());
        let mut hooks = json!({
            // `AskUserQuestion` isn't available headless, so there it never runs.
            "PreToolUse": [{"matcher": "AskUserQuestion", "hooks": [{
                "type": "command",
                "command": format!("{pb} hook question"),
                "timeout": ASK_TIMEOUT_SECONDS,
            }]}],
            "PermissionRequest": [{"hooks": [{
                "type": "command",
                "command": format!("{pb} hook permission-request"),
                "timeout": ASK_TIMEOUT_SECONDS,
            }]}],
            "Stop": [{"hooks": [{
                "type": "command",
                "command": format!("{pb} hook stop"),
            }]}],
            // An API error ends a turn with this and no `Stop`. No matcher:
            // every error is told.
            "StopFailure": [{"hooks": [{
                "type": "command",
                "command": format!("{pb} hook stop-failure"),
            }]}],
        });
        if input.mode == StepMode::Interactive {
            // A message Claude took: review comments typed into the terminal,
            // or a person's in the Session tab.
            hooks["UserPromptSubmit"] = json!([{"hooks": [{
                "type": "command",
                "command": format!("{pb} hook user-prompt-submit"),
            }]}]);
            // A terminal that ends without SessionEnd exited abnormally.
            hooks["SessionEnd"] = json!([{"hooks": [{
                "type": "command",
                "command": format!("{pb} hook session-end"),
            }]}]);
            // Only a terminal has Claude's own permission dialog: a tool that
            // ran there closes the ask. Async, so no tool waits for it.
            for (event, name) in [
                ("PostToolUse", "post-tool-use"),
                ("PostToolUseFailure", "post-tool-use-failure"),
            ] {
                hooks[event] = json!([{"hooks": [{
                    "type": "command",
                    "command": format!("{pb} hook {name}"),
                    "async": true,
                }]}]);
            }
            file.insert(
                "statusLine".to_string(),
                json!({"type": "command", "command": format!("{pb} statusline --then-user")}),
            );
        }
        file.insert("hooks".to_string(), hooks);
    }
    let mut allow: Vec<String> = input
        .permissions
        .map(|rules| {
            rules
                .allow
                .iter()
                .map(|rule| rule.as_str().to_string())
                .collect()
        })
        .unwrap_or_default();
    if !allow.iter().any(|rule| rule == REPORT_TOOL) {
        allow.push(REPORT_TOOL.to_string());
    }
    let mut rules = Map::new();
    rules.insert("allow".to_string(), json!(allow));
    if let Some(permissions) = input.permissions {
        if !permissions.ask.is_empty() {
            rules.insert("ask".to_string(), json!(rule_strings(&permissions.ask)));
        }
        if !permissions.deny.is_empty() {
            rules.insert("deny".to_string(), json!(rule_strings(&permissions.deny)));
        }
    }
    file.insert("permissions".to_string(), Value::Object(rules));
    Value::Object(file)
}

/// `path` as one `sh` word: Claude Code runs a hook command through a shell,
/// so a folder with a space would split it. A plain path stays as it is.
pub(super) fn shell_quoted(path: &str) -> String {
    let plain = path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c));
    if plain {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// A permission or question ask waits for the queue for up to a day (D15).
const ASK_TIMEOUT_SECONDS: u64 = 86_400;

/// The run plugin's `report` tool, always allowed: without the rule it raises
/// a `PermissionRequest` in `default` mode.
const REPORT_TOOL: &str = "mcp__plugin_patchbay-worker_patchbay__report";

/// Claude Code's `Stop` hook input.
#[derive(Debug, Clone, Deserialize)]
pub struct StopInput {
    /// The session the hook fires in.
    pub session_id: String,
    /// True when the run is stopping again after a block.
    pub stop_hook_active: bool,
    /// The session's transcript.
    pub transcript_path: PathBuf,
    /// The session's working directory.
    pub cwd: PathBuf,
}

/// The `Stop` hook's reply when it refuses the stop.
#[derive(Debug, Clone)]
pub struct StopBlock {
    /// What the agent is told.
    pub reason: String,
}

impl StopBlock {
    /// The JSON Claude Code reads.
    pub fn to_json(&self) -> Value {
        json!({"decision": "block", "reason": self.reason})
    }
}

/// Claude Code's `PermissionRequest` hook input.
#[derive(Debug, Clone, Deserialize)]
pub struct PermissionRequestInput {
    /// The session the hook fires in.
    pub session_id: String,
    /// The tool asking.
    pub tool_name: String,
    /// What it was called with.
    pub tool_input: Value,
    /// Rules Claude Code offers to add.
    #[serde(default)]
    pub permission_suggestions: Vec<Value>,
    /// The session's working directory.
    pub cwd: PathBuf,
    /// Claude Code's permission mode.
    pub permission_mode: String,
}

/// A rule "allow for this session" adds, in Claude Code's terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRule {
    /// The tool the rule is about.
    pub tool: String,
    /// What it narrows to, such as `cargo test:*`; none: the whole tool.
    pub content: Option<String>,
}

/// The rule "allow for this session" adds for this request: never Claude
/// Code's own suggestions. None when a tool Patchbay narrows lacks the field
/// to narrow by: the whole tool would allow far more than was asked.
pub fn session_rule(input: &PermissionRequestInput) -> Option<SessionRule> {
    let field = |name: &str| input.tool_input.get(name)?.as_str();
    let content = match input.tool_name.as_str() {
        "Bash" => Some(field("command").map(bash_rule)?),
        "Write" | "Edit" | "MultiEdit" | "Read" => {
            Some(field("file_path").map(|p| file_rule(p, &input.cwd))?)
        }
        "NotebookEdit" => Some(field("notebook_path").map(|p| file_rule(p, &input.cwd))?),
        "WebFetch" => Some(field("url").and_then(domain_rule)?),
        _ => None,
    };
    Some(SessionRule {
        tool: input.tool_name.clone(),
        content,
    })
}

/// `cargo test:*` for `cargo test -p x`: the command and its subcommand, so
/// allowing `cargo test` never allows `cargo publish`. A compound command
/// gets itself: Claude Code checks each part on its own, so a prefix rule
/// would promise more than it does.
fn bash_rule(command: &str) -> String {
    let compound = command.contains(['&', '|', ';', '`', '\n']) || command.contains("$(");
    if compound {
        return command.to_string();
    }
    let plain = |word: &str| {
        !word.is_empty()
            && !word.starts_with('-')
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    let mut words = command.split_whitespace();
    let first = words.next().unwrap_or_default();
    match words.next() {
        Some(second) if plain(first) && plain(second) => format!("{first} {second}:*"),
        _ => format!("{first}:*"),
    }
}

/// The file's directory, recursive, relative to the working directory; a
/// file at the root gets `./name`, anything else its exact path. Claude
/// Code reads these paths gitignore-style: a bare `/x` is relative to the
/// settings, so an absolute path needs `//`.
fn file_rule(path: &str, cwd: &Path) -> String {
    let inside = Path::new(path)
        .strip_prefix(cwd)
        .ok()
        .filter(|inside| !inside.as_os_str().is_empty());
    let Some(inside) = inside else {
        return format!("/{path}");
    };
    match inside.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => format!("{}/**", dir.to_string_lossy()),
        None => format!("./{}", inside.to_string_lossy()),
    }
}

/// `domain:example.com` for `https://example.com/a`.
fn domain_rule(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    (!host.is_empty()).then(|| format!("domain:{host}"))
}

/// The `PermissionRequest` reply.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionReply {
    /// Run the tool.
    Allow,
    /// Run the tool and add a session rule, so later matching calls skip the hook.
    AllowForSession {
        /// The rule to add.
        rule: SessionRule,
    },
    /// Refuse it, telling the agent why.
    Deny {
        /// The reason the agent reads.
        message: Option<String>,
    },
}

impl PermissionReply {
    /// The JSON Claude Code reads.
    pub fn to_json(&self) -> Value {
        let decision = match self {
            Self::Allow => json!({"behavior": "allow"}),
            Self::AllowForSession { rule } => {
                let mut added = json!({"toolName": rule.tool});
                if let Some(content) = &rule.content {
                    added["ruleContent"] = json!(content);
                }
                json!({"behavior": "allow", "updatedPermissions": [{
                    "type": "addRules",
                    "rules": [added],
                    "behavior": "allow",
                    "destination": "session",
                }]})
            }
            Self::Deny { message: None } => json!({"behavior": "deny"}),
            Self::Deny {
                message: Some(message),
            } => json!({"behavior": "deny", "message": message}),
        };
        json!({"hookSpecificOutput": {
            "hookEventName": "PermissionRequest",
            "decision": decision,
        }})
    }
}

/// The ask's text, `Bash: cargo publish  ·  always: Bash(cargo publish:*)`:
/// the tool and the one field that says what it does, then the rule
/// `always` adds, if any. Any other tool, or a known one missing its field, shows
/// its input as one line of JSON. Never cut short: a long or multi-line
/// command stays whole and the display clips it.
pub fn ask_text(input: &PermissionRequestInput) -> String {
    let tool = &input.tool_name;
    let what = match short_form(input) {
        Some(short) => short,
        None => input.tool_input.to_string(),
    };
    match session_rule(input) {
        Some(SessionRule {
            tool: ruled,
            content: Some(content),
        }) => format!("{tool}: {what}  ·  always: {ruled}({content})"),
        Some(SessionRule { tool: ruled, .. }) => format!("{tool}: {what}  ·  always: {ruled}"),
        None => format!("{tool}: {what}"),
    }
}

fn short_form(input: &PermissionRequestInput) -> Option<String> {
    let field = |name: &str| input.tool_input.get(name)?.as_str().map(str::to_string);
    match input.tool_name.as_str() {
        "Bash" => field("command"),
        "Write" | "Edit" | "MultiEdit" | "Read" => {
            field("file_path").map(|p| relative(&p, &input.cwd))
        }
        "NotebookEdit" => field("notebook_path").map(|p| relative(&p, &input.cwd)),
        "WebFetch" => field("url"),
        "WebSearch" => field("query"),
        "Glob" | "Grep" => field("pattern"),
        _ => None,
    }
}

/// A path inside the working directory, relative to it; the working
/// directory itself stays whole, so the ask never ends in nothing.
fn relative(path: &str, cwd: &Path) -> String {
    match Path::new(path).strip_prefix(cwd) {
        Ok(inside) if !inside.as_os_str().is_empty() => inside.to_string_lossy().into_owned(),
        _ => path.to_string(),
    }
}

fn rule_strings(rules: &[PermissionRule]) -> Vec<&str> {
    rules.iter().map(PermissionRule::as_str).collect()
}
