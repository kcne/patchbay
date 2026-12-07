//! Agent and route steps in the foreground: `claude -p` in the run's workdir,
//! its `stream-json` read for the session and shown as the assistant's text
//! and one line per tool call, its stderr passed through.

use std::env;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use pb_core::StepMode;
use pb_harness::claude_code::{LaunchSpec, StreamError, claude_program, signal};
use serde_json::Value;
use tracing::warn;

use crate::carry::{
    AgentDone, AgentRun, AgentRuns, AgentSignal, InterruptAsked, NotSent, ResultLine, ShellEnd,
};
use crate::hooks::{HookCall, Hooks};
use crate::login_env::StepEnvironment;
use crate::shell::{Stream, forward, lined, show};
use crate::stop::Ending;

/// How often a run's output is set aside to look for a hook that waits.
const HOOK_POLL: Duration = Duration::from_millis(20);

/// Runs agent and route steps with this process's terminal as their output,
/// in the login shell's environment.
///
/// Headless runs only: it owns no terminal. Interactive is the default (D14),
/// so `patchbayd start` and `resume` fail the run of a step that doesn't say
/// `mode = "headless"`. Both go with #250.
pub(crate) struct ForegroundClaude<'a> {
    environment: &'a StepEnvironment,
    ending: Ending,
    /// Where the runs' hooks go; none where no daemon listens.
    hooks: Option<Hooks>,
}

impl<'a> ForegroundClaude<'a> {
    pub(crate) fn new(environment: &'a StepEnvironment, ending: &Ending) -> Self {
        Self {
            environment,
            ending: ending.clone(),
            hooks: None,
        }
    }

    /// Gives every run a token and the daemon's socket, so its `Stop` and
    /// `PermissionRequest` hooks reach the daemon (#218).
    pub(crate) fn with_hooks(mut self, hooks: Hooks) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// The `claude` program: `PATCHBAY_CLAUDE`, else `claude` on the login
    /// shell's PATH, as an absolute path. The error says what to set.
    pub(crate) fn find(&self) -> Result<PathBuf, String> {
        let named = claude_program(env::var_os("PATCHBAY_CLAUDE").as_deref());
        let found = if named.to_string_lossy().contains('/') {
            named.canonicalize().ok().filter(|path| is_program(path))
        } else {
            self.on_path(&named)
        };
        found.ok_or_else(|| {
            format!(
                "agent steps run `{}`, which isn't there; put claude on your PATH or set \
                 PATCHBAY_CLAUDE",
                named.display()
            )
        })
    }

    fn on_path(&self, name: &PathBuf) -> Option<PathBuf> {
        let path = self
            .environment
            .get()
            .iter()
            .find(|(variable, _)| variable == "PATH")
            .map(|(_, path)| path.clone())?;
        env::split_paths(&path)
            .map(|folder| folder.join(name))
            .find(|candidate| is_program(candidate))
    }
}

/// Whether `path` is a file someone may run.
fn is_program(path: &std::path::Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

impl AgentRuns for ForegroundClaude<'_> {
    fn run(&mut self, run: AgentRun, on: &mut dyn FnMut(AgentSignal)) -> AgentDone {
        if run.mode == StepMode::Interactive {
            return AgentDone {
                end: ShellEnd::NotStarted(
                    "interactive steps run in a terminal patchbayd owns: use `patchbayd serve`"
                        .to_string(),
                ),
            };
        }
        let mut spec = run.spec;
        // The run's hooks arrive on `calls` while its process runs.
        let (calls, hook_calls) = mpsc::channel();
        let token = self.hooks.as_ref().map(|hooks| hooks.tokens.issue(calls));
        if let Some(token) = &token {
            spec.env
                .push(("PATCHBAY_TOKEN".to_string(), token.as_str().to_string()));
        }
        let done = self.spawn_and_wait(spec, &run.interrupt, &hook_calls, on);
        if let (Some(hooks), Some(token)) = (&self.hooks, &token) {
            hooks.tokens.retire(token);
        }
        done
    }

    fn socket(&self) -> Option<PathBuf> {
        self.hooks.as_ref().map(|hooks| hooks.socket.clone())
    }
}

impl ForegroundClaude<'_> {
    /// Starts `spec`'s process and waits for it, passing its output, and the
    /// hooks it runs, to `on`.
    fn spawn_and_wait(
        &mut self,
        spec: LaunchSpec,
        interrupt: &InterruptAsked,
        hook_calls: &mpsc::Receiver<HookCall>,
        on: &mut dyn FnMut(AgentSignal),
    ) -> AgentDone {
        let environment = self.environment.get().to_vec();
        self.ending.spawning();
        let spawned = Command::new(&spec.program)
            .env_clear()
            .envs(environment)
            .envs(spec.env)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            // Claude must not wait for a person: answers come in through ours.
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own process group, as a shell step's: see `stop`.
            .process_group(0)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let end = if self.ending.not_spawned() {
                    ShellEnd::Stopped
                } else {
                    ShellEnd::NotStarted(format!(
                        "couldn't start {}: {error}",
                        spec.program.display()
                    ))
                };
                return AgentDone { end };
            }
        };
        self.ending
            .spawned(i32::try_from(child.id()).unwrap_or_default());
        on(AgentSignal::Spawned);
        let (lines, received) = mpsc::channel();
        thread::scope(|scope| {
            if let Some(out) = child.stdout.take() {
                let lines = lines.clone();
                scope.spawn(move || forward(out, Stream::Out, lines));
            }
            if let Some(err) = child.stderr.take() {
                let lines = lines.clone();
                scope.spawn(move || forward(err, Stream::Err, lines));
            }
            drop(lines);
            loop {
                // A hook waits for its answer, and `claude` says nothing meanwhile.
                while let Ok(call) = hook_calls.try_recv() {
                    on(AgentSignal::Hook(call));
                }
                on(AgentSignal::Tick);
                self.send_interrupt(interrupt, on);
                match received.recv_timeout(HOOK_POLL) {
                    Ok((Stream::Err, line)) => {
                        show(Stream::Err, &line);
                        on(AgentSignal::Shown(lined(&line)));
                    }
                    Ok((Stream::Out, line)) => stream_line(&String::from_utf8_lossy(&line), on),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        // `claude` may close its streams and then run a hook: keep answering
        // hooks until it exits, and the ones that came as it did.
        let waited = loop {
            while let Ok(call) = hook_calls.try_recv() {
                on(AgentSignal::Hook(call));
            }
            on(AgentSignal::Tick);
            self.send_interrupt(interrupt, on);
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => match hook_calls.recv_timeout(HOOK_POLL) {
                    Ok(call) => on(AgentSignal::Hook(call)),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    // No hook can come any more: just wait.
                    Err(mpsc::RecvTimeoutError::Disconnected) => break child.wait(),
                },
                Err(error) => break Err(error),
            }
        };
        while let Ok(call) = hook_calls.try_recv() {
            on(AgentSignal::Hook(call));
        }
        // A run the daemon asked to stop ends however it ends; nothing is recorded of it.
        let stopped = self.ending.ended();
        let end = match waited {
            _ if stopped => ShellEnd::Stopped,
            Ok(status) => match (status.code(), status.signal()) {
                (Some(code), _) => ShellEnd::Exit(code),
                (None, Some(signal)) => ShellEnd::Signal(signal),
                (None, None) => ShellEnd::Unread("ended with no exit code".to_string()),
            },
            Err(error) => ShellEnd::Unread(format!("couldn't wait for it: {error}")),
        };
        AgentDone { end }
    }

    /// Sends the interrupt a client asked for, if one did.
    fn send_interrupt(&self, interrupt: &InterruptAsked, on: &mut dyn FnMut(AgentSignal)) {
        if interrupt.take() {
            let sent = self.ending.interrupt();
            on(AgentSignal::InterruptSent(
                sent.then_some(()).ok_or(NotSent::Ended),
            ));
        }
    }
}

/// Handles one line of `claude`'s stdout: a used signal goes to `on`, the
/// readable part to this terminal. A line that isn't JSON is shown as it is.
fn stream_line(line: &str, on: &mut dyn FnMut(AgentSignal)) {
    let line = line.trim_end_matches(['\n', '\r']);
    match signal(line) {
        Ok(Some(signal)) => on(AgentSignal::Stream(signal)),
        Ok(None) => {}
        Err(StreamError::NotJson(_)) => {
            show(Stream::Out, line.as_bytes());
            on(AgentSignal::Shown(lined(line.as_bytes())));
        }
        Err(error) => warn!("{error}"),
    }
    if let Some(text) = shown(line) {
        show(Stream::Out, text.as_bytes());
        on(AgentSignal::Shown(lined(text.as_bytes())));
    }
    if let Some(result) = result_line(line) {
        on(AgentSignal::Result(result));
    }
}

/// What Claude's final `result` line says about the run; none for any other line.
fn result_line(line: &str) -> Option<ResultLine> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value["type"].as_str() != Some("result") {
        return None;
    }
    let usage = &value["usage"];
    Some(ResultLine {
        duration_ms: value["duration_ms"].as_u64(),
        cost_usd: value["total_cost_usd"].as_f64(),
        turns: value["num_turns"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok()),
        input_tokens: usage["input_tokens"].as_u64(),
        output_tokens: usage["output_tokens"].as_u64(),
        reply: value["result"].as_str().map(str::to_string),
    })
}

/// What a stream line shows a person: an assistant message's text as written
/// and a line per tool call, `▸ Edit src/main.rs`. Nothing for the rest.
fn shown(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value["type"].as_str() != Some("assistant") {
        return None;
    }
    let mut lines = Vec::new();
    for block in value["message"]["content"].as_array()? {
        match block["type"].as_str() {
            Some("text") => lines.extend(block["text"].as_str().map(str::to_string)),
            Some("tool_use") => lines.push(tool_line(block)),
            _ => {}
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// `▸ <tool> <main argument>`: the file, command, pattern or url, if it has one.
fn tool_line(block: &Value) -> String {
    let name = block["name"].as_str().unwrap_or("tool");
    let main = ["file_path", "command", "pattern", "url"]
        .iter()
        .find_map(|key| block["input"][key].as_str())
        .and_then(|text| text.lines().next());
    match main {
        Some(main) => format!("▸ {name} {main}"),
        None => format!("▸ {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_text_and_tool_calls_are_shown() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"On it"},{"type":"tool_use","name":"Bash","input":{"command":"ls\nwc"}},{"type":"tool_use","name":"Task","input":{}}]}}"#;

        assert_eq!(shown(line).as_deref(), Some("On it\n▸ Bash ls\n▸ Task"));
    }

    #[test]
    fn a_result_line_gives_its_cost_time_turns_and_tokens() {
        let line = r#"{"type":"result","subtype":"success","total_cost_usd":0.84,"duration_ms":372000,"num_turns":41,"usage":{"input_tokens":1000,"output_tokens":200}}"#;

        let result = result_line(line);

        assert_eq!(
            result,
            Some(ResultLine {
                duration_ms: Some(372_000),
                cost_usd: Some(0.84),
                turns: Some(41),
                input_tokens: Some(1000),
                output_tokens: Some(200),
                reply: None,
            })
        );
    }

    #[test]
    fn a_result_line_gives_the_agents_last_reply() {
        let result = result_line(r#"{"type":"result","result":"Added the flag."}"#);

        assert_eq!(
            result.and_then(|result| result.reply).as_deref(),
            Some("Added the flag.")
        );
    }

    #[test]
    fn a_result_line_that_says_little_gives_what_it_says() {
        let result = result_line(r#"{"type":"result","num_turns":2}"#);

        assert_eq!(
            result,
            Some(ResultLine {
                turns: Some(2),
                ..ResultLine::default()
            })
        );
        assert_eq!(result_line(r#"{"type":"assistant"}"#), None);
        assert_eq!(result_line("not json"), None);
    }

    #[test]
    fn other_lines_show_nothing() {
        let init = r#"{"type":"system","subtype":"init","session_id":"s"}"#;
        let result = r#"{"type":"result","result":"done"}"#;

        assert_eq!(
            (shown(init), shown(result), shown("not json")),
            (None, None, None)
        );
    }
}
