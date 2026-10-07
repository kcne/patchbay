# Patchbay architecture

Compiled from the [Patchbay architecture doc](https://claude.ai/artifact/QVfpRYQczhQpT2gYeedhw3) on 2026-10-05.

Patchbay is a local-first macOS app for running coding agents (Claude Code, Codex, ACP agents) in parallel, in git worktrees, through workflows you design as graphs. A human comes back only when an agent needs them, through one ask queue. This doc is the source of truth for how Patchbay is built: change a decision by editing its row in Decisions, in the same PR. The plan lives in GitHub issues of `kcne/patchbay` (D27).

[Design system](https://claude.ai/artifact/UsLKDTeA6PmTgwvCMghDqT) · [Clickable prototype](https://claude.ai/artifact/Edj9F4s9TAzRAHn25Rnxyg) · Design codename: RACK

## Product

One brief becomes one patch: a worktree, one or more **sweeps** (a workflow carried out step by step), and a PR at the end.

1. Pick a brief: an issue or a note.
2. Patchbay creates a worktree and starts a **patch** on a **workflow**: a graph of **steps**, each with its own agent, effort and devices.
3. Each step starts fresh and passes a **handoff** file forward.
4. The human answers **asks** (permission, question, review, pick, halted, overlap, limit, idle, timeout) from one queue.
5. When a sweep ends, halts or is stopped, a person or the orchestrator decides what happens next: another sweep, an instruction, or closing the patch (D35, D38).
6. The patch ends when a person closes it: merged, cancelled or removed (D39).

**Views:** Plan (inbox of briefs, workflow editor) · Patches (every patch as a row with its step bar; terminals, step view, review) · History (runs on a clock-time timeline, with time spent waiting on you) · Settings and first run. The ask queue is a layer over every view (⌘K).

**Vocabulary:** every name for a Patchbay concept, in code, UI, protocol, docs and issues, comes from `VOCABULARY.md` (D32). The core words: workflow, step, edge, outcome, patch, brief, sweep, run, terminal, handoff, lane, ask, autonomy, device, harness.

## Decisions

D21–D25 came from the 5 Oct 2026 review; D26–D31 from the planning session the same day; D32 from the vocabulary review on 6 Oct; D33–D34 from the re-plan on 7 Oct; D35–D39 from the patch lifecycle review on 7 Oct.

| # | Decision | Why |
| --- | --- | --- |
| D1 | GPUI via **gpui-component 0.7.1**, which pins `gpui-pre =0.3.8`. Pin exact versions; upgrade deliberately. | GPU text at terminal density; dock, virtual tables, editor included. Webviews fall short on terminal input and IME. |
| D2 | **macOS only** for v1. Then Linux, then Windows. | Focus |
| D3 | Terminal: **alacritty\_terminal 0.26** + **portable-pty 0.9** | Same stack as Zed and Paneflow |
| D4 | **App + daemon** (`patchbayd`) + **CLI** (`patchbay`). The daemon starts on first use. | Agents outlive the window; CLI for free; remote daemon later |
| D5 | M0: the daemon owns PTYs behind `TerminalHost`. M2: a per-terminal shim (dtach-style, reattachable). Not tmux. | One decoder, exact rendering and replay |
| D6 | **JSON-RPC 2.0 over a Unix socket**, with subscriptions (no polling) | Same shape as LSP, MCP, ACP; debuggable with `socat` |
| D7 | Hooks reach Patchbay through a command hook, `patchbay hook <event>`, by absolute path. Each hook has a fixed policy for when the daemon is unreachable. | No open port; blocking hooks can't wait on a disk queue |
| D8 | **SQLite (WAL) event log** is the source of truth; state tables are rebuildable projections. Workflows: `.patchbay/workflows/*.toml`, committed. Handoffs: in the worktree, git-excluded, copied into the log. Secrets: macOS Keychain. | History, stats and replay for free; minimal PRs |
| D9 | Recordings: **raw byte log** per terminal (seq, time, bytes), zstd when the terminal exits, keyframes for seeking, asciicast v2 as export. Kept 30 days. | asciicast stores UTF-8 strings, so it can't replay raw bytes exactly |
| D10 | Workflow format: **TOML** + JSON Schema. A workflow's fingerprint is the hash of its content, excluding `[layout]`; its id is the file stem. | Diffable; moving a step changes nothing |
| D11 | Engine = **decider**: `decide(state, cmd) -> Vec<Event>`, `evolve(state, event) -> state`. Pure, in `pb-core`. | Given/when/then tests; replay; determinism |
| D12 | Run completion rules: see Runs and handoffs | — |
| D13 | Harnesses: **Claude Code (M0)**, Codex (M1, after a spike), ACP (M2). The adapter trait is designed against all three. | Claude Code has the richest hooks |
| D14 | Interactive **PTY + hooks** by default; per-step `mode` allows headless later | Take-over is a core promise |
| D15 | Permission hook timeout 24h; `idle` and `timeout` asks after N minutes; permission rules auto-answer safe cases under `auto` autonomy | The queue is the one place you answer |
| D16 | Plugins v1: **TOML manifest + script** (JSON in/out). v2: **WASM** (WIT, wasmtime). | Easy for agents to write; v2 sandboxes |
| D17 | Dual **Apache-2.0 / MIT**. Repo `kcne/patchbay` is private until stable. | — |
| D18 | **TDD and CUPID** from day one | — |
| D19 | Built locally in Claude Code through stage skills: `plan` → `build` → `qa` → `inspect` → `resolve`. `/ship <issue>` plans with the human, then `just ship-stages` (`cargo xtask ship`) runs each later stage as a fresh headless `claude -p` in the issue's worktree; `resolve` opens the PR. One PR per issue, one open at a time. Actions run CI and the PR review agent only. | Human in the loop; nothing reviews its own work; low cost |
| D20 | Claude Code gets Patchbay's hooks and statusline per run via `--settings <file>`. `~/.claude` is never edited. The user's own hooks still run, so Patchbay detects and shows them. | Nothing to undo; no surprises |
| D21 | **Ports live with their adapters.** Each adapter crate defines its trait and ships an in-memory fake behind a `fake` feature. `pb-core` has no ports. | The decider emits effects; it never calls I/O |
| D22 | **Edges route on outcomes** (`on`). `loop_cap` = times a loop edge may be taken per sweep (D38). Every outcome has an edge or is an end (D36). | Review and route steps have more than two exits |
| D23 | **Handoff gate cap:** at most 2 blocks per run, then the agent may stop and the engine records `HandoffMissing`. | Claude Code has no Stop-loop protection |
| D24 | Worktrees live under App Support, in `worktrees/<repo-dir>-<hash6>/<patch-name>`. Handoffs are excluded via `.patchbay/handoffs/` in the repo's `$GIT_COMMON_DIR/info/exclude`. | No changes to the user's committed files |
| D25 | **Events are versioned** (`type` + `v`). `pb-store` upcasts old versions on read; stored events are never rewritten. | Schema can evolve without rewriting history |
| D26 | **Docs stay lean.** Markdown in the repo: `ARCHITECTURE.md`, `VOCABULARY.md`, `CLAUDE.md` (`AGENTS.md` is a symlink), `.claude/skills/*/SKILL.md`. No ADR folder. Protocol and formats are documented by JSON Schema and rustdoc. | Fewer files to drift |
| D27 | **The plan lives on GitHub.** Milestones M0–M3; epic issues with native sub-issues; blocked-by links; a Projects board with Status (Todo, Ready, In progress, Review, Done), Workstream (Engine, UI) and Size (S, M, L). Issues are self-contained: spec, types, acceptance test names; how far ahead they are written is D33. Open questions are settled by the issue that needs the answer, which edits this table. | One place to see what's next; agents need no private links |
| D28 | **Two workstreams.** Engine and UI run in parallel. The UI workstream starts once `pb-proto` lands, against a mock daemon. | UI and protocol meet early |
| D29 | **CI split.** ubuntu runs fmt, clippy and nextest for non-UI crates. macOS runs `pb-theme`, `pb-term`, `pb-ui` and e2e, only when those paths change or on `main`. | Private-repo macOS minutes cost 10x |
| D30 | **Design system port by screen.** Components are ported to GPUI when a milestone's screens need them. Each component issue carries its rules, its props as the Rust API, and its tokens. A gallery binary in `pb-ui` shows every ported component for comparison with the design previews. | Screens ship first; the design stays exact |
| D31 | **Patchbay naming everywhere.** RACK was the design codename; code, crates and the design system use Patchbay. | One name |
| D32 | **One vocabulary.** `VOCABULARY.md` names every Patchbay concept: one concept, one word, in code, UI, protocol, docs and issues. When anything else names a concept differently, `VOCABULARY.md` wins and the other place is fixed. A new term goes into it in the PR that introduces the term. | Agents and humans read the same words; crates, UI and issues don't drift apart |
| D33 | **Plan two epics ahead.** Detailed sub-issues exist only for the current and the next epic. Epics further out stay mid-level: goal, shape, key decisions, done when. When an epic becomes next, its sub-issues are written against the code as it is then. | Issues written weeks ahead drifted from the code and the vocabulary within days, and agents read stale detail as spec |
| D34 | **Walking skeleton first.** Before RPC, the store and the UI, `patchbayd start <workflow> "<brief>"` carries a patch in the foreground: worktree, shell, review and headless Claude Code (`claude -p`) steps, events as JSON lines in `<data>/patches/<patch>.jsonl`. The loop lives in `pb-daemon`; the patch actor later wraps it behind a channel. SQLite comes with the daemon's store when it needs queries and subscriptions. The Claude Code hook contracts are proven by a spike before the adapter is built. | Something usable early, so Patchbay's own development runs on it; every later layer is built against something that runs; the riskiest assumptions are tested first |
| D35 | **Hybrid engine.** The decider (D11) stays the spine. Asks are answered by a person or by the **orchestrator**, a long-lived agent that gets the ask, the handoffs and the log (`answered_by = "human" \| "orchestrator"`, like `picker = "judge"`). Its answers are events, like a person's. | Patches can run on their own without losing replay, determinism or exact history |
| D36 | **Every run reports its outcome, and an outcome without an edge is an end.** An agent writes `Outcome: success \| fail \| <custom>` in its handoff; the handoff gate (D23) enforces it. A route step is an agent step whose outcome is one of its custom outcomes. An outcome with no edge ends the sweep with that outcome, at a decision point (D38); validation notes it (info `UnroutedOutcome`) and never rejects it. A patch halts only at runtime: a loop cap reached, a crashed run, a route agent's outcome outside its step's, or the handoff gate running out. | Authors don't have to wire every `fail`; a missing edge asks what next instead of getting stuck; halted always means something unexpected |
| D37 | **Stop continues in place.** Stop interrupts the run (`RunInterrupted`). Resume continues the **same run**: the same agent session (`claude --resume`) with a new terminal on the run; a shell step runs its command again. **Resteer** = stop, then a new prompt in the same run. **Stop and hand off** = the agent writes its handoff (Patchbay writes one from the run's output when it can't), and the sweep ends interrupted. A sweep's workflow never changes mid-run. | Matches how people steer agents; a usage limit is a stop and a resume |
| D38 | **A patch is one or more sweeps.** A sweep is one workflow carried out on a patch, pinned to that workflow and its fingerprint (D10) and started from the previous sweep's last handoff. Run numbers and loop caps count per sweep. **Instruct** = a sweep of one inline agent step with the person's prompt. New sweeps start at **decision points**: one place where a patch waits to be told what next, with a reason, `ended{outcome}`, `halted{why}` or `stopped`, and a suggested answer per reason (an ended `fail` suggests retry, an ended `changes` instruct with the review comments, an ended `success` the PR). A patch ends only when a person closes it: merged, cancelled or removed. | Follow-ups and one-off instructions without a new patch, a new branch or ad-hoc steps |
| D39 | **Cancel and remove replace discard.** Cancel closes the patch and keeps its worktree, branch and log. Remove also deletes the worktree and branch; the log stays in History. A review is answered `approve` or `changes`, or with cancel or remove; `discard` is no longer an outcome. | Discard mixed routing with ending a patch, and left unclear what gets deleted |

## Process model

One daemon per user owns every agent, so agents keep running when the window closes. The app and the CLI are thin RPC clients; agents reach the daemon only through `patchbay hook`.

```
┌──────────────┐  JSON-RPC (unix socket)  ┌──────────────────────────────────────────────┐
│ Patchbay.app │ ◀──────────────────────▶ │ patchbayd  (one per user, starts on use)     │
│ GPUI, RPC    │  requests + subscriptions│                                              │
└──────────────┘                          │  patch actors        engine (pb-core, pure)  │
┌──────────────┐  JSON-RPC                │  harness adapters    store (SQLite events)   │
│ patchbay CLI │ ◀──────────────────────▶ │  TerminalHost (PTYs) git (worktrees, diffs)  │
└──────▲───────┘                          └──────────────────────▲───────────────────────┘
       │ patchbay hook <event>                                   │ PTY
┌──────┴──────────────────────────────────────────────────────────┴──┐
│ agent in a PTY: claude, codex, ACP agent                            │
└─────────────────────────────────────────────────────────────────────┘
```

- **Startup:** the app or CLI connects; if the socket is missing it spawns `patchbayd --detach` and retries with backoff for up to 2 s. A lock file enforces one daemon per user.
- **Shutdown:** the daemon stays up while any patch is active, and exits after 10 minutes idle with no clients (a setting).
- **Logs:** `~/Library/Logs/Patchbay/patchbayd.log` (JSON, `tracing`).
- **Data:** `~/Library/Application Support/Patchbay/` holds `patchbay.db`, `recordings/`, `worktrees/`, `devices/`.

## Crates

A Cargo workspace (edition 2024, MSRV pinned in `rust-toolchain.toml`) of 12 crates. The **May depend on** column is the dependency rule, enforced in CI by `cargo xtask check-deps`. Each port trait lives in the crate that implements it, with an in-memory fake behind a `fake` feature (D21).

| Crate | Job | May depend on | Ports it owns |
| --- | --- | --- | --- |
| `pb-core` | Domain types, workflow model + validation, decider, autonomy rules. No I/O, async runtime, GPUI or SQLite. | nothing internal | — |
| `pb-proto` | JSON-RPC types, generated JSON Schema, protocol version | `pb-core` | — |
| `pb-store` | SQLite event log, projections, migrations, event upcasters | `pb-core` | `Store` |
| `pb-git` | Worktrees, branches, diff/stat, merge; shells out to `git` | `pb-core` | `Git` |
| `pb-pty` | Terminals in PTYs (portable-pty; shim in M2), recorder | `pb-core` | `TerminalHost` |
| `pb-harness` | `claude/` (M0), `codex/` (M1), `acp/` (M2); settings and hook generation | `pb-core`, `pb-proto` | `Harness`, `LimitSource` |
| `pb-devices` | Device manifests, parameter model, plugin script runner | `pb-core` | `DeviceRunner` |
| `pb-daemon` | `patchbayd`: RPC server, patch actors, wiring | every library crate except `pb-ui`, `pb-term`, `pb-theme` | `Clock`, `IdGen`, `Keychain` |
| `pb-cli` | `patchbay`: hook and statusline shims, recording export, `init`, `status`, `attach` | `pb-proto`, `pb-harness` | — |
| `pb-theme` | Generated from `tokens.json`: Rust consts + gpui-component theme | nothing internal | — |
| `pb-term` | `alacritty_terminal` state → GPUI element | `pb-theme` | — |
| `pb-ui` | Patchbay.app views and components. Talks only RPC. | `pb-proto`, `pb-theme`, `pb-term` | — |

**Tools:** `tools/fake-agent` (scripted agent firing hook events from YAML) · `tools/mock-anthropic` (scripted Messages API for e2e) · `tools/mock-daemon` (serves scripted `pb-proto` events on a socket, so the UI workstream runs without the real daemon) · `tools/tokens2rust` (codegen for `pb-theme`).

**Other top-level paths:** `ARCHITECTURE.md` (this doc) · `CLAUDE.md` + `AGENTS.md` symlink · `design/tokens.json` (design tokens, input to `tokens2rust`) · `schema/` (generated JSON Schema) · `.claude/skills/` · `.github/` · `.patchbay/` (dogfooding from M1).

## Protocol

JSON-RPC 2.0 as newline-delimited frames. Every connection starts with `initialize { client, protocol_version }`. Method names are domain verbs.

| Method | Purpose |
| --- | --- |
| `repo.open {path}` | Register a repo; returns package manager and default branch |
| `workflow.list / get / save / validate` | `save` writes TOML and returns the new fingerprint |
| `inbox.list / route / snooze / draft_details` | Plan inbox (M1+) |
| `patch.start {workflow, brief, branch?, autonomy, account?, paused?}` | Creates a worktree, starts the first step, returns `PatchId` |
| `patch.pause / resume / stop / cancel / remove` | Patch lifecycle (D37, D39) |
| `patch.resteer {patch, prompt}`, `patch.hand_off {patch}` | Stop the current run and steer it, or end the sweep with a handoff (D37) |
| `sweep.start {patch, workflow \| prompt}` | Start a sweep at a decision point: a workflow, or one inline agent step (D38) |
| `step.open {patch, step}` | Terminals, files, handoff and devices for the step view |
| `terminal.attach`, `terminal.input {terminal, bytes}`, `terminal.take_over / hand_back` | Terminal access; take-over pauses the agent |
| `ask.list`, `ask.answer {ask, action, payload}` | The ask queue |
| `review.diff {patch}`, `review.decide {patch, decision, comments[]}` | Review |
| `history.query {range, filters}` | Timeline rows |
| `limits.get` | Account windows, reported or estimated, with their age |
| `settings.get / set` | Settings |

- **Subscriptions:** `subscribe {topics: ["patches", "asks", "limits", "terminal:<id>"]}`. The server pushes `event` notifications with the domain event. `terminal:<id>` pushes `{seq, t, bytes_b64}` chunks; `seq` counts per terminal.
- **Reconnect:** the client sends its `since_seq` cursor; the server replays from the event log, or from the recording for terminals.
- **Versioning:** `protocol_version` is semver; only additive changes within a major. Public enums are `#[non_exhaustive]`. `docs/protocol.md` and `schema/*.json` are generated in CI and snapshot-tested with `insta`.

## Engine

The engine is a pure decider in `pb-core`. It never performs I/O: it emits effect requests as events, and the daemon's adapters act on them and feed results back as commands.

```rust
pub trait Decider {
    type State; type Command; type Event; type Error;
    fn decide(state: &Self::State, cmd: &Self::Command) -> Result<Vec<Self::Event>, Self::Error>;
    fn evolve(state: Self::State, event: &Self::Event) -> Self::State;
    fn initial() -> Self::State;
}
```

- **Aggregates:** `Patch` (all routing, across its sweeps) and `Account` (an account's limit windows and readings). Settings are a config file (§ Code style and testing), not an aggregate.
- **Effect events:** `TerminalRequested`, `WorktreeRequested`, `AskRaised`, `HandoffRequired`, `RunInterrupted`, `RunResteered`. **Result commands:** `TerminalExited`, `HookReceived`, `RunFinished`, `HumanAnswered`.
- **Decision points (D38):** where a patch waits, with a reason: `ended{outcome}` (an outcome with no edge), `halted{why}` (runtime only) or `stopped` (a person). The answers: retry the step, instruct, continue anyway (after a loop cap), start a sweep with a workflow, resume and resteer (after a stop), open the PR, cancel, remove. Each reason suggests one: `ended` on `success` or `approve` → open the PR; on `fail` → retry; on `changes` → instruct with the review comments; on a custom outcome → start a sweep. A person or the orchestrator answers (D35); under `bypass` autonomy the orchestrator may take the suggestion without asking.
- Time and IDs come in through commands; the engine never reads a clock or generates IDs.
- Every stored event carries `type` and `v`. Old versions are upcast on read in `pb-store` (D25).

**Initial events** (append-only):

| Group | Events |
| --- | --- |
| Patch lifecycle | `PatchCreated{brief, branch}`, `WorktreeRequested{branch}`, `WorktreeReady{path, branch}`, `PatchPaused / Resumed / Stopped`, `PatchHalted`, `PatchMerged / Cancelled / Removed` |
| Sweeps | `SweepStarted{workflow, workflow_fingerprint, from_handoff}`, `SweepEnded{outcome}` |
| Steps and runs | `StepEntered{step, run}`, `TerminalRequested{step, run, kind}`, `RunStarted{terminal}`, `RunInterrupted{reason}`, `RunResumed{terminal}`, `RunResteered{prompt}`, `RunFinished{step, run, outcome}` |
| Handoffs | `HandoffWritten{path, sha}`, `HandoffMissing` |
| Routing | `EdgeTaken{edge, outcome}`, `LoopCapReached{edge}` |
| Asks | `AskRaised{kind, text, …}`, `AskAnswered{action, by}` |
| Agent activity | `PermissionDecided{rule?}`, `TookOver`, `HandedBack{commands}` |
| Fan-out | `LaneStarted / Finished`, `TakePicked`, `PartsMerged`, `MergeConflict` |
| Limits | `LimitReading{account, window, used, resets_at, source, as_of}`, `LimitReached` |
| Review | `ReviewDecided`, `PrOpened{url}`, `Merged` |

## Workflows

A workflow is a TOML file in `.patchbay/workflows/`. Edges route on the outcome of the step they leave (D22), and the workflow's fingerprint is the hash of everything except `[layout]` (D10). A workflow's id is its file stem (`feature.toml` → `feature`); `name` is a display label.

| Step kind | Outcomes (`on`) | Default |
| --- | --- | --- |
| `agent`, `shell` | `success`, `fail` | `success` |
| `review` | `approve`, `changes` | `approve` |
| `route` | its own custom outcomes | none; every edge names one |
| `fanout`, `pick`, `merge` | `success`, `fail` | `success` |

- `loop_cap` on a loop edge = how many times that edge may be taken in one sweep. Taking it once more halts the patch and raises a `halted` ask (`LoopCapReached`).
- A route step's agent gets the step's custom outcomes in its prompt and writes one as its handoff's outcome (D36). An outcome outside them gets one retry, then a `halted` ask.
- An **end** is any outcome with no edge (D36): the sweep ends there with that outcome, at a decision point. A step with no edges out is an end on every outcome.
- Loops are found from the graph: a DFS from `start` follows each step's edges on its default outcome first, then other outcomes in file order, then `fail`; an edge into a step still on the DFS stack is a loop edge. Canvas position doesn't matter.
- Validation is pure (`Workflow::validate(self) -> Result<ValidWorkflow, Vec<Diagnostic>>`) and returns the same diagnostics the editor shows. Err comes only with an error and holds every diagnostic; `ValidWorkflow` carries the warnings and infos, its loop edges, and the edge each step takes on each outcome. Each `DiagnosticId`:
  - Errors on the shape, which stop the other rules: `MissingStart` (start names no step) · `DuplicateStep` · `UnknownStep` (an edge into or out of nothing) · `OutcomeNotForKind` (an `on` the step's kind never ends with, per the table above).
  - Errors on the graph: `Unreachable` (no path from start) · `LoopWithoutCap` · `RouteNeedsTwoOuts` · `RouteEdgeWithoutOutcome` (every edge leaving a route step names a custom outcome) · `FanoutNotClosed` (a takes fan-out needs a pick with `of` = it; a parts fan-out a merge with `of` = it, or a merge without `of` paired with it like brackets: repeatedly, a merge without `of` closes its one nearest parts fan-out, the only one with a path to it through no unpaired parts fan-out or merge and none of the fan-out's own merges, so in `p1 → p2 → m2 → m1` `m2` closes `p2` and then `m1` closes `p1`) · `NoEnd` (no reachable step without an edge out, so every path loops and can only halt).
  - Info `UnroutedOutcome`: a reachable step that has edges out can end with an outcome that has none, so the sweep ends there on it (D36). The editor shows it on the step.
  - Warning `ShipWithoutReview`: a shell step running `gh pr create`, `gh pr merge` or `git push` is reachable from start without passing a review step.

```toml
# .patchbay/workflows/feature.toml
name = "Feature"
start = "plan"

[[step]]
id = "plan"
kind = "agent"
label = "Plan"
harness = "claude-code"
model = "opus"
effort = "high"
prompt = "prompts/plan.md"
handoff.required = ["What I did", "Decisions and why", "Known gaps", "For the next step"]

[[step]]
id = "impl"
kind = "agent"
label = "Implement"
harness = "claude-code"
model = "sonnet"
effort = "high"
devices.permissions = { write = "allow", shell = "ask", network = "deny", git_push = "deny" }

[[step]]
id = "tc"
kind = "shell"
label = "Typecheck"
command = "pnpm tsc --noEmit"

[[step]]
id = "review"
kind = "review"
label = "Review"
prompt = "Diff, checks and handoff"

[[step]]
id = "pr"
kind = "shell"
label = "Open PR"
command = "gh pr create --fill"

[[edge]]
from = "plan"
to = "impl"

[[edge]]
from = "impl"
to = "tc"

[[edge]]
from = "tc"
to = "review"

[[edge]]
from = "tc"
to = "impl"
on = "fail"
loop_cap = 3

[[edge]]
from = "review"
to = "pr"          # on = "approve" (default)

[[edge]]
from = "review"
to = "impl"
on = "changes"
loop_cap = 3

[layout]            # editor only; not part of the fingerprint
plan = [30, 190]
impl = [220, 190]
tc = [410, 190]
review = [600, 190]
pr = [790, 190]
```

**Fan-out (M2).** Each lane runs in its own worktree, branched from the patch's worktree at the fan-out. Takes mode closes with a pick step, parts mode with a merge step.

```toml
[[step]]
id = "takes"
kind = "fanout"
mode = "takes"          # or "parts": lanes_from = { step = "plan", section = "Subtasks" } or count = 4
lanes = [
  { harness = "claude-code", model = "opus" },
  { harness = "codex", model = "gpt-5.3" },
  { harness = "claude-code", model = "sonnet" },
]
on_lane_fail = "continue"   # or "retry_once"

[[step]]
id = "pick"
kind = "pick"
of = "takes"
picker = "human"        # or "judge", with judge = { harness = "claude-code", model = "opus" }, criteria = "…"
# parts mode closes with kind = "merge": merge = "git" | "handoffs", on_conflict = "ask" | "agent"
```

## Runs and handoffs

Every run ends with a handoff, so the next step always has one. Agents write their own; Patchbay writes them for shell, review, fan-out, pick and merge steps.

| Step kind | Finished when | Outcome | Handoff written by |
| --- | --- | --- | --- |
| agent / Claude Code | `Stop` fires **and** a valid handoff exists. Otherwise the hook blocks with "Write your handoff to $PATCHBAY\_HANDOFF with sections: …", at most 2 times (D23), then `HandoffMissing` → `halted` ask. | The handoff's `Outcome:` (D36) | The agent |
| agent / Codex (M1) | The turn completes. A missing handoff gets up to 2 follow-up turns, then `HandoffMissing`. | same | The agent |
| agent / ACP (M2) | `session/prompt` returns; same follow-up rule | same | The agent |
| shell | Process exits | exit 0 = `success`, else `fail` | Patchbay: command, exit code, last 200 lines of output |
| review | `AskAnswered` | `approve` / `changes`; cancel and remove close the patch (D39) | Patchbay: the decision and review comments |
| fanout | Every lane finished, or the lane-failure rule decides | `success` / `fail` | Patchbay: one section per lane |
| pick / merge | Pick made, or merge clean or resolved | `success` / `fail` | Patchbay: what was picked or merged |

- Optional wall-clock timeout per step (default off) raises a `timeout` ask.
- **Path:** `$PATCHBAY_HANDOFF` = `<worktree>/.patchbay/handoffs/<seq>-<step>-r<run>.md`. `seq` is the two-digit order of runs in the patch, across its sweeps (`03-impl-r2.md`). The folder is git-excluded (D24), and every handoff is copied into the event log.
- Patchbay writes the frontmatter; the agent writes the sections and the `Outcome:` line. Valid = an outcome the step can end with, and every required section exists and isn't empty.
- The next step's prompt gets the previous handoff prepended. Steps never share a conversation.

```markdown
---
patch: rate-limit
step: impl
run: 2
from: { harness: claude-code, model: sonnet-4.6 }
started: 2026-10-05T14:10:00Z
finished: 2026-10-05T15:20:00Z
diff: { files: 3, add: 110, del: 6 }
checks: { typecheck: fail(3) }
---
Outcome: success

## What I did
## Decisions and why
## Known gaps
## For the next step
```

## Claude Code adapter

Patchbay drives Claude Code with per-run settings and command hooks; `~/.claude` is never edited (D20). Every contract here is checked against the pinned Claude Code version in the e2e tier.

```rust
pub trait Harness {
    fn id(&self) -> HarnessId;
    fn detect(&self, env: &Env) -> Detection;                        // installed, version, signed in, limits, the user's own hooks
    fn launch(&self, req: &LaunchRequest) -> LaunchSpec;             // argv, env, cwd, settings file
    fn on_hook(&self, ev: HookEnvelope) -> (Vec<Command>, HookReply); // normalize → engine commands
    fn limits(&self) -> Option<Box<dyn LimitSource>>;
    fn capabilities(&self) -> Caps;                                   // can_block_stop, permission_decisions, …
}
```

**Launch:** `claude --settings <run_dir>/settings.json [--model …] "<prompt>"`. The prompt is the step prompt with the previous handoff and the rules prepended. Env: `PATCHBAY_SOCKET`, `PATCHBAY_PATCH`, `PATCHBAY_STEP`, `PATCHBAY_RUN`, `PATCHBAY_HANDOFF`.

**Generated settings** — `<pb>` is the absolute path to the bundled `patchbay` binary (D7):

```json
{
  "hooks": {
    "PermissionRequest": [{ "hooks": [{ "type": "command", "command": "<pb> hook permission-request", "timeout": 86400 }] }],
    "Stop":              [{ "hooks": [{ "type": "command", "command": "<pb> hook stop" }] }],
    "StopFailure":       [{ "matcher": "rate_limit", "hooks": [{ "type": "command", "command": "<pb> hook stop-failure" }] }],
    "Notification":      [{ "matcher": "idle_prompt|permission_prompt", "hooks": [{ "type": "command", "command": "<pb> hook notification" }] }],
    "PostToolUse":       [{ "hooks": [{ "type": "command", "command": "<pb> hook post-tool-use", "async": true }] }],
    "SessionStart":      [{ "hooks": [{ "type": "command", "command": "<pb> hook session-start" }] }]
  },
  "statusLine": { "type": "command", "command": "<pb> statusline --then-user" }
}
```

| Event | What Patchbay does | If the daemon is unreachable |
| --- | --- | --- |
| `PermissionRequest` | Waits for the queue, then replies `{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"\|"deny"}}}`. Exit code 2 is ignored for this event. On timeout or error Claude asks in its own terminal. | Print nothing, exit 0: Claude asks in the terminal |
| `Stop` | Blocks with `{"decision":"block","reason":…}` until the handoff is valid, at most 2 times per run (D23) | Allow the stop; queue `HandoffMissing` to disk |
| `StopFailure` (`rate_limit`) | `LimitReached` → `limit` ask. Output is ignored by Claude. | Queue to disk |
| `Notification` `idle_prompt` | → `idle` ask | Queue to disk |
| `Notification` `permission_prompt` | Marks the ask "answer in the terminal" | Queue to disk |
| `PostToolUse`, `SessionStart` | Activity and terminal bookkeeping | Queue to disk |

- **The user's own hooks still run.** Claude Code adds `--settings` hooks to those from `~/.claude` and the project. `detect()` lists them, first-run and the step view show them, and a user `PermissionRequest` hook that answers first is flagged as bypassing the queue.
- **Statusline:** `--settings` replaces the user's statusLine, so `patchbay statusline --then-user` reads the user's command from their settings files itself (user, then project and local, in Claude's precedence order). It forwards `rate_limits.five_hour` / `seven_day` (`used_percentage`, `resets_at` in Unix seconds) as `LimitReading{source: "statusline", as_of}`, then runs the user's command and prints its output. Windows appear for Pro/Max after the first response and may be missing.
- "Allow for this session" needs a permission-rule field in the `PermissionRequest` reply; its exact name is an open question.
- The undocumented OAuth usage endpoint is off by default and labelled unofficial.

## Codex and ACP adapters

Both come after M0. Codex starts with a spike, because the current plan may not work.

- **Codex (M1).** The plan: Codex runs in the PTY, with `codex app-server` for exec/patch approvals and `account/rateLimits/read` + `…/updated`. Risk: app-server serves its own sessions, so it probably won't see approvals from the TUI session in the PTY. **Spike before M1 planning:** confirm, or drive Codex entirely through app-server and render its output. Limit windows are matched by `windowDurationMins`; a missing window isn't shown.
- **ACP (M2).** `session/request_permission` → `permission` ask. `usage_update` gives context only; plan limits are estimated and shown with `~`.

## Worktrees, terminals and recordings

Every patch gets its own worktree and every terminal is recorded as raw bytes, so History can replay exactly what the terminal showed.

**Worktrees (D24)**

- Location: `~/Library/Application Support/Patchbay/worktrees/<repo-dir>-<hash6>/<patch-name>/`, overridable per repo in settings. `<repo-dir>` is the repo's folder name, readable in Finder; `<hash6>` is the first 6 hex characters of the sha256 of the repo's path, so two repos with the same folder name don't share a folder.
- Branch: `pb/<patch-name>` unless `patch.start` names one.
- Creating a worktree first adds `.patchbay/handoffs/` to `$GIT_COMMON_DIR/info/exclude` (once), which covers every worktree without touching committed files. Only handoffs: `.patchbay/` also holds committed workflows. Once `repo.open` exists it can do this up front.
- Created with `git worktree add -b <branch> <path> <HEAD sha>`; an existing branch or path is an error, never reused.
- Fan-out lanes get their own worktree each, branched from the patch's worktree.

**Terminals (`pb-pty`)**

- `TerminalHost`: `spawn`, `write`, `resize`, `kill`, `subscribe`, `reattach`. M0 runs in-process with portable-pty; M2 swaps in the shim.
- Take-over: `terminal.take_over` interrupts the agent (harness-specific) and hands input to the user. `hand_back` resumes, and the commands the user ran are appended to the next handoff ("You ran: …"). The UI always shows who's driving. Resteer (D37) uses the same interrupt, then sends the new prompt instead of handing input over.

**Recordings (D9)**

- While live: `recordings/<terminal>.pbrec`, append-only frames of `{seq, t, bytes}`. The same stream feeds subscribers.
- When the terminal exits: compressed with zstd. A crash leaves at most the last partial frame, which is dropped on read.
- A keyframe (the full screen) is stored every 60 s or 1 MB of output, so seeking replays from the nearest keyframe.
- `patchbay export <terminal>` writes asciicast v2. Kept 30 days by default.

**Rendering (`pb-term`)**

- One `alacritty_terminal::Term` per attached terminal in the UI, drawn as a GPUI element: glyph atlas via GPUI's text system, selection, scrollback, links, IME via GPUI input handlers.
- Block characters (U+2580–U+259F) are drawn as geometry to avoid visible gaps.

## Code style and testing

Tests come first in every PR, and CUPID is the review checklist.

**CUPID** (Dan North): **Composable** — small crates, narrow `pub` surfaces · **Unix** — one job per crate and per CLI subcommand · **Predictable** — deterministic engine; tests are the spec · **Idiomatic** — rustfmt, `clippy -D warnings` plus selected pedantic lints · **Domain-based** — the words in `VOCABULARY.md` (Patch, Step, Run, Terminal, Lane, Handoff, Ask…); never Manager, Handler, Util.

**Patterns**

1. Functional core, imperative shell. Ports live with their adapters (D21); tests use the `fake` feature.
2. Decider + event sourcing. Projections are pure folds over events.
3. Actors over locks: one Tokio task per patch owns its state. No `Arc<Mutex<…>>` around domain state.
4. Types that rule out bugs: newtype IDs; typestate lifecycles (`Terminal<Running>` → `Terminal<Exited>`); `#[non_exhaustive]` public enums; parse, don't validate.
5. Errors: `thiserror` in libraries, `anyhow` only in binaries and `tools/*` (dev tooling, never linked into the product). No `unwrap`/`expect` outside tests and `main` (clippy-enforced).
6. Observability: `tracing` spans `patch{id}` > `step{id,run}`; JSON logs; `patchbay doctor` dumps them.
7. UI is a projection: GPUI entities hold view state only; domain state comes from subscriptions; styling only through `pb-theme` tokens.
8. Config: typed `serde` structs with defaults; one settings file, one schema.

**Test order in every PR:** failing tests named after the issue's acceptance criteria → implementation → refactor. CI checks that the PR adds tests.

| Tier | Tooling | Covers | Runs |
| --- | --- | --- | --- |
| Unit | `cargo nextest`; given/when/then helpers for the decider; `proptest` for validation; `insta` for protocol JSON and TOML round-trips | `pb-core`, `pb-proto`, codecs | Every save and PR |
| Integration | `tools/fake-agent` in a real PTY through `patchbayd`; temp git repos | Daemon, RPC, PTY, store, recording, git | Every PR |
| End-to-end | Pinned `claude` CLI + `tools/mock-anthropic` with env isolation | Hook, permission, Stop and statusline contracts; drift between Claude versions | Every PR (pinned); nightly (`latest`) |
| UI | `TestAppContext`; `insta` snapshots of view models; screenshots later | Views, keyboard paths | Every PR |
| Manual | The clickable prototype; release checklist | Feel, density | Before milestones |

- **E2E isolation:** `ANTHROPIC_BASE_URL=http://127.0.0.1:<port>`, `CLAUDE_CONFIG_DIR=<tmp>`, `DISABLE_TELEMETRY=1`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, a canary API key, `NO_PROXY=127.0.0.1`, hooks via `--settings`, sanitised `PATH`.
- **`mock-anthropic`:** keys conversations by assistant turn plus tool results, checks each `tool_result` before advancing, and has a record mode (passthrough proxy) that turns a real session into a script.
- **CI** (GitHub Actions; ubuntu for non-UI crates, macOS for pb-theme, pb-term, pb-ui and e2e on path change or main, D29): `fmt`, `clippy -D warnings`, `nextest`, `cargo-deny` (licences, bans), `cargo xtask check-deps` (dependency rule), schema and protocol snapshots, the e2e job, `cargo-machete`.

## Agent development framework

Agents build Patchbay through the same gates Patchbay puts on its own agents. One issue = one crate (two at most), one behaviour, about 200–500 lines including tests, acceptance criteria written as test names.

| Piece | Content |
| --- | --- |
| `CLAUDE.md` + `AGENTS.md` symlink | Under \~150 lines: what Patchbay is, crate map, dependency rule, TDD order, CUPID, `just` commands, "never edit generated files", the Rust and GPUI conventions agents need, and a pointer to `ARCHITECTURE.md` |
| `.claude/skills/` | Stages: `plan` (issue → `.work/plan.md`, interviews the human, no code) · `build` (red tests, then green, then refactor) · `qa` (fresh context; edge-case tests) · `inspect` (fresh context; CUPID, dependency rule, test quality, naming; findings only) · `resolve` (fixes qa and inspect findings, opens the PR). `ship` chains them. `gpui` holds the UI rules and loads on UI paths. Stages hand over through `.work/` in the worktree, in the handoff format of § Runs and handoffs. |
| `cargo xtask ship` (`just ship-stages`) | Runs `build` → `qa` → `inspect` → `resolve`, each as a fresh headless `claude -p` with a JSON-schema result. Each stage loads only the project's config (no user MCP servers, plugins or skills), with its model and effort set per stage (`SHIP_<STAGE>_MODEL`, `SHIP_<STAGE>_EFFORT`; default `opus`, `medium`). Logs stream to `.work/logs/run-<k>/`; a small fix rechecks only `inspect`, a larger one `qa` and `inspect`, at most 3 rounds, counted in `.work/rounds` once each round's `resolve` returns, so a resume doesn't reset them (starting from `build` does). A recheck round (`.work/rounds` at 1 or more) reviews only the diff since the previous report's `Reviewed:` commit. qa blocks only on bugs a person hits in normal use or a broken acceptance criterion; the rest are known gaps listed in the PR. The run ends with a cost, time and token summary per stage. |
| `.claude/settings.json` | PostToolUse on `*.rs` → `cargo check -p <crate>`. Stop → `just test-touched` must pass, or block with the failures. `env` makes nextest and cargo print only failures in Claude sessions. |
| `.github/` | Issue form `ISSUE_TEMPLATE/task.yml` (Behaviour, Spec, Acceptance tests, Crates, Out of scope, Design reference) · labels `crate:*`, `epic`, `ui` · CI workflows (D29) · PR review agent. No PR template: the PR checklist lives in `CLAUDE.md`, and CI checks that a PR adds tests. |
| GitHub Project | Board fields Status, Workstream, Size (D27). An issue moves to Ready when its blockers are closed. |
| `justfile` | `test`, `test-touched`, `e2e`, `ui`, `gallery`, `gen` (tokens, schema), `lint`, `wt-new` / `wt-done` (worktree per issue in `.worktrees/`) |
| Dogfooding (M1+) | `.patchbay/workflows/patchbay-dev.toml`: Plan → Tests (red) → Implement → nextest → Review agent → You → PR |

When dogfooding, the repo's own Stop hook runs alongside Patchbay's handoff gate (D20). Both must pass for a run to finish.

## UI and theme

The UI is built on gpui-component and styled only through `pb-theme`, which is generated from `tokens.json`. No literal colours anywhere else.

**Theme (`tools/tokens2rust` → `pb-theme`)**

- Reads both themes from `tokens.json`. Must handle `{name}` aliases, `#hex` and `rgba()` colours, CSS multi-shadows (including the `0 0 0 1px` ring), and CSS font-family stacks. These are the theme codegen issue's acceptance tests.
- Type: IBM Plex Sans and Plex Mono, bundled (listed in `type.fonts`, OFL-1.1).
- Density: row 24 px, control 22 px, device 168 px tall, cell 168 px wide.
- Amber `attention` is reserved for "needs you now". All text tokens meet their stated contrast rules in both themes.

**Components.** gpui-component provides the dock (resizable panels, draggable tabs), virtual table, list, select, input and code editor. Patchbay builds on them: Cell, Pipeline, TrackHeader, DeviceFrame, Knob, LimitMeter, AttentionItem, Timeline, TakesCompare.

**Porting the design system (D30).** The design system's components are React references; Patchbay rebuilds each one in Rust on gpui-component. What carries over exactly: tokens (codegen), each component's rules, and its props, which become the Rust builder API. Rendering and interaction (knob drag, fader, keyboard) are rebuilt. Components are ported when a milestone's screens need them. `just gallery` opens a window with every ported component in both themes, for side-by-side comparison with the design previews.

| Screen | Built from |
| --- | --- |
| Patches | RunMatrix + bottom panel (Devices / Terminal) + StepView + ReviewView |
| Plan | PlanInbox + WorkflowEditor |
| History | Timeline + DataTable |
| Other | Settings, FirstRun, DeviceStudio |

**Keyboard:** ⌘K queue · ⏎ / ⌥⏎ / ⌫ / → answer · ⌥1–9 takes · ⌘N new patch · ⌘↵ open step · ⌘⌥B / ⌘⌥I panels · ⌘S save workflow · ⌘, settings.

## Plugins v1

A plugin is a device: a TOML manifest plus a script that reads JSON on stdin and writes JSON on stdout. Patchbay draws it with its own controls.

```
~/.patchbay/devices/bundle-size/
  device.toml
  check.sh
```

```toml
name = "Bundle size"
version = 1
kind = "tool"
cols = 4
runs_at = "step_end"          # step_start | step_end | on_demand
reads = ["worktree"]
runs = ["pnpm build --json"]
network = "none"
can_fail_step = true

[[param]]
id = "budget"
control = "knob"
label = "Budget"
min = 50
max = 800
step = 10
unit = "kB"
default = 250

[[param]]
id = "when"
control = "segmented"
label = "Over budget"
options = ["warn", "fail"]
default = "warn"

[display]
control = "meter"
value = "result.kb / params.budget"
readout = "{result.kb} kB / {params.budget}"

[exec]
command = "./check.sh"
```

- Declared permissions are shown at approval and fixed afterwards; a new version asks again.
- v1 enforcement: `runs` allow-list; cwd locked to the worktree; network denied via a `sandbox-exec` profile where possible, otherwise shown as policy, not enforcement.
- v2: the same manifest, with logic as a WASM component (WIT world `patchbay:device`) under wasmtime.

## Milestones

M0 is one patch end to end on Claude Code. Items 1–3a come first, in order; the rest follow in the order listed, each epic's sub-issues written when it is next (D33). It runs as two workstreams (D28); each item below is an epic issue on GitHub, split into sub-issues of one crate and one behaviour each.

**M0 — one patch end to end**

*Engine workstream*

1. Scaffold: workspace, CI (D29), justfile, `CLAUDE.md`, agents, issue form.
2. `pb-core` workflow model: IDs, outcome-routed edges, TOML parse/serialize, fingerprint, validation diagnostics + proptest.
3. `pb-core` Patch decider: enter step, run finished, outcome routing, loops, loop cap, phase lifecycle; then handoff gate cap and lifecycle commands.
3a. Walking skeleton (D34): events as JSON lines, `pb-git` worktree creation, `patchbayd start` in the foreground, agent steps through `claude -p`. Alongside it, the Claude Code hook spike.
4. `pb-core` ask model, autonomy (manual / auto / bypass) and permission rules (allow / ask / deny).
5. `pb-proto`: `initialize`, `workflow.*`, `patch.*`, `ask.*`, `terminal.*`, `subscribe`; schema snapshot.
6. `pb-store`: picks rusqlite or sqlx; event log with versioned events and upcasters, projections, replay from cursor. Until then a patch's log is a JSON-lines file (D34).
7. `pb-git`: worktrees under App Support, branch naming, `info/exclude`, diff stat + unified diff.
8. `pb-pty`: in-process `TerminalHost`, resize, input, raw-byte recorder with keyframes.
9. `tools/fake-agent` + integration harness (temp repo, daemon on a temp socket).
10. `pb-daemon`: RPC server, patch actors, wiring.
11. `pb-cli`: `hook` with the daemon-down policy, `statusline --then-user`, `init`, `status`, `attach`, `export`.
12. `pb-harness/claude`: settings with absolute paths, launch spec, hook mapping, handoff gate, statusline limits, user-hook detection.
13. `tools/mock-anthropic` + e2e: permission → allow → handoff → handoff gate → shell step → loop once. Settles the permission-rule field and the take-over interrupt.

*UI workstream* (starts after `pb-proto`)

14. `tools/mock-daemon`: scripted `pb-proto` events for UI work.
15. `pb-theme` codegen from `design/tokens.json`; Plex fonts bundled.
16. Component kit, M0 set, + gallery.
17. `pb-term`: `alacritty_terminal` → GPUI element.
18. `pb-ui` shell: title bar, rail, RunMatrix, status bar, daemon connection.
19. `pb-ui` Terminal panel: live terminal, take-over / hand-back.
20. `pb-ui` ask queue: permission, halted, review; keyboard.
21. `pb-ui` review view: diff, approve → `gh pr create`.

*Both workstreams:* 22. M0 demo script + manual checklist, on the real daemon.

| Milestone | Scope |
| --- | --- |
| M1 — daily driver | Codex spike, then the Codex adapter · Plan inbox (GitHub via `gh`, routing, batch start) · workflow editor · step view · limits in the title bar · settings · first run · dogfooding begins |
| M2 — parallel at scale | Fan-out (takes / parts, lane worktrees, pick and merge steps) · overlap asks · History timeline + replay · shim `TerminalHost` · ACP adapter · plugins v1 + Device Studio |
| M3 — release candidate | Performance budgets (60 fps with 20 live terminals; idle CPU < 1%) · signing and notarization · auto-update · public repo |

## Open questions

Each has the issue that settles it.

| Question | Settled in |
| --- | --- |
| `rusqlite` vs `sqlx` for `pb-store`. Leaning `rusqlite` + `refinery`, synchronous on a dedicated thread. JSON lines until then (D34). | M0 store epic |
| Exact field for "allow for this session" in the `PermissionRequest` reply | M0 e2e epic |
| Take-over interrupt per harness (Claude Code: Esc? a hook?) | M0 e2e epic, then M1 for Codex |
| Can a TUI Codex session's approvals go through `codex app-server`? If not, drive Codex through app-server only. | M1 spike |
| Can Codex be pointed at a mock backend through a custom provider `base_url`? | M1 spike |
| Commit `.patchbay/handoffs/` per workflow? Default no (D8). | After dogfooding |
| Real per-workflow cost data to replace the sample estimates | Once History has enough runs |
| Trademark and domain check for "Patchbay" | Before going public (M3) |

## Change log

| Date | Change |
| --- | --- |
| 2026-10-07 | Patch lifecycle review: the orchestrator can answer asks (D35); agents write their outcome in the handoff, an outcome without an edge ends the sweep at a decision point (info `UnroutedOutcome` replaces `UnroutedFail`), halts are runtime-only (D36); stop continues the same run, plus resteer and stop and hand off (D37); a patch is one or more sweeps, closed only by a person; a decision point has a reason (ended, halted, stopped) and a suggested answer (D38); cancel and remove replace discard, which is no longer an outcome (D39). |
| 2026-10-07 | `cargo xtask ship` spends fewer tokens per issue: review rounds persist in `.work/rounds`, rechecks review only the new diff, qa blocks only on bugs met in normal use, stages load only the project's config with model and effort per stage, test output shows only failures, the summary shows tokens per stage (#136). |
| 2026-10-07 | Worktree folders are `<repo-dir>-<hash6>`, not `<repo-id>`: readable in Finder, and needed before repos are registered. `create_worktree` writes the `info/exclude` entry until `repo.open` exists (D24, #126). |
| 2026-10-07 | Re-plan after the first two days: plan two epics ahead (D33), walking skeleton first with events as JSON lines and a Claude Code hook spike (D34). Detailed sub-issues beyond the decider and skeleton epics closed; epics kept mid-level. Stage skills probe the domain: plan explains behaviour and trade-offs, qa attacks invariants, inspect reviews design against the next issues, resolve fixes small findings. |
| 2026-10-06 | Vocabulary review: `VOCABULARY.md` names every concept (D26, D32). Renamed throughout: Track → Patch, Session → Terminal (`TerminalHost`), attention item → Ask, Workspace → Repo, source → brief, edge `max` → `loop_cap`, loop limit → loop cap, workflow version → fingerprint, validation checks → diagnostics, Stop gate → handoff gate. Step kinds are `agent`, `shell`, `review`, `route`, `fanout`, `pick`, `merge`; ask kinds `halted`, `overlap`, `idle`, `timeout` replace `failure`, `collision`, `stalled`; autonomy is manual / auto / bypass; lanes and judges name agents with `{ harness, model }`; the build process's lanes are workstreams (D27, D28). The Workspace aggregate becomes `Account`. |
| 2026-10-05 | `cargo xtask ship` (`just ship-stages`) replaces the `ship-stages` workflow: stages run as headless `claude -p`, so `/ship` no longer needs the workflow tool (D19). |
| 2026-10-05 | Stage skills replace the four build agents: `/ship` runs plan, build, qa, inspect and resolve, each later stage a fresh agent in its own worktree (D19, D26). |
| 2026-10-05 | Planning session: lean docs, no ADR folder (D26); plan on GitHub (D27); two lanes and `tools/mock-daemon` (D28); CI split (D29); design system port by screen + gallery (D30); Patchbay naming (D31); local agents (D19). Milestones rewritten as epics. |
| 2026-10-05 | Applied the [architecture review](https://claude.ai/artifact/KWzdnD7T8E6xW1hozM3TtK): ports live with adapters (D21); outcome-routed edges and per-edge `max` (D22); Stop-gate cap (D23); worktree location and `info/exclude` (D24); event versioning (D25); raw-byte recordings (D9); content-hash workflow versions (D10); daemon-down hook policy, absolute hook paths and user-hook detection (D7, D20); portable-pty 0.9; Codex spike before M1. Tokens renamed from RACK to Patchbay, with fonts listed. |
| 2026-10-05 | First version, from the original architecture draft. |

## References

- [Claude Code hooks](https://code.claude.com/docs/en/hooks) · [Claude Code statusline](https://code.claude.com/docs/en/statusline)
- [gpui-component (crates.io)](https://crates.io/crates/gpui-component) · [gpui-component (GitHub)](https://github.com/gpui-ce/gpui-component)
- [Paneflow: a native terminal for AI coding agents in Rust/GPUI](https://dev.to/arthurj-dev/building-a-native-terminal-for-ai-coding-agents-in-rust-gpui-2bg4)
- [Vibe Kanban architecture](https://deepwiki.com/BloopAI/vibe-kanban)
- [Zed extensions (WASM/WIT)](https://zed.dev/blog/zed-decoded-extensions)
- [Real Claude Code on a mock backend (clud #1323)](https://github.com/zackees/clud/issues/1323)
- [Actors with Tokio — Alice Ryhl](https://ryhl.io/blog/actors-with-tokio/)
- [CUPID — Dan North](https://dannorth.net/cupid-for-joyful-coding/)
- Decider pattern: Jérémie Chassaing, "Functional Event Sourcing Decider"
