# Patchbay architecture

Compiled from the [Patchbay architecture doc](https://claude.ai/artifact/QVfpRYQczhQpT2gYeedhw3) on 2026-10-05.

Patchbay is a local-first macOS app for running coding agents (Claude Code, Codex, ACP agents) in parallel, each patch in its own workdir (a git worktree by default), through workflows you design as graphs. A human comes back only when an agent needs them, through one ask queue. This doc is the source of truth for how Patchbay is built: change a decision by editing its row in Decisions, in the same PR. The plan lives in GitHub issues of `kcne/patchbay` (D27).

[Design system](https://claude.ai/artifact/UsLKDTeA6PmTgwvCMghDqT) · [Clickable prototype](https://claude.ai/artifact/Edj9F4s9TAzRAHn25Rnxyg) · Design codename: RACK

## Product

One brief becomes one patch: a workdir, one or more **phases**, each run by a **driver**: one agent **session**, or a **workflow** carried out step by step, and whatever the patch should end in: a PR, a commit, files.

1. Pick a brief: an issue or a note.
2. Patchbay creates a **workdir** (a git worktree by default) and starts a **patch** on a **session** (one agent conversation, as in Claude Code: the default for a plain prompt) or a **workflow**: a graph of **steps**, each with its own agent, effort and devices. The workflow is there when you want one, never forced (D38).
3. Each step runs a skill or a prompt in its harness, in a fresh session by default, and passes a **handoff** file forward.
4. The human answers **asks** (permission, question, review, next; pick and overlap come with fan-out) from one queue, in the app, the terminal or Claude Code (D47). Questions and permissions come from the harness itself and go back to it (D49).
5. A phase that ends with `success` just shows **finished**: nothing joins the queue, you look when you like and send the next message (D36). When a phase can't go on, the patch opens a `next` ask, a **decision point**: continue, rerun, go to a step, follow up with a fresh session or another workflow, or close (D38). Only a person goes past a run cap (D22).
6. What reaches a person has already passed the workflow's checks, and is reviewed on one page: the handoffs, a diff per run, the checks' results (D46).
7. The patch ends when someone closes it. Shipping it, as a PR, a commit or files, is a follow-up workflow (D39).

**Views:** Plan (inbox of briefs, workflow editor) · Patches (every patch as a row with its step bar; terminals, step view, review) · History (runs on a clock-time timeline, with time spent waiting on you) · Settings and first run. The ask queue is a layer over every view (⌘K).

**Vocabulary:** every name for a Patchbay concept, in code, UI, protocol, docs and issues, comes from `VOCABULARY.md` (D32). The core words: workflow, step, edge, outcome, patch, brief, workdir, phase, run, terminal, handoff, lane, ask, decision point, autonomy, device, harness.

## Decisions

D21–D25 came from the 5 Oct 2026 review; D26–D31 from the planning session the same day; D32 from the vocabulary review on 6 Oct; D33–D34 from the re-plan on 7 Oct; D35–D39 from the patch lifecycle review on 7 Oct; D48 from the remote hosts research on 9 Oct; D49 and the v4 rewrites (D15, D22, D23, D35–D38, D40, D42, D43) from the thin-core review on 10 Oct; D51 from the skill source change on 16 Oct (#205); D53–D55 and the rewrites of D14, D38 and D47 from the app design session on 18 Dec (#431).

| # | Decision | Why |
| --- | --- | --- |
| D1 | GPUI via **gpui-component 1.2.0** on the official `gpui =0.3.0`. Pin exact versions; upgrade deliberately. Dependencies are optimised in dev builds too, so `just ui` draws within a frame. | GPU text at terminal density; dock, virtual tables, editor included. Webviews fall short on terminal input and IME. |
| D2 | **The app is macOS only** for v1, then Linux, then Windows. **The daemon and the CLI build and run on Linux** from M0 (D48). | Focus; cloud hosts run Linux |
| D3 | Terminal: **libghostty-vt 1.1.0** (libghostty-rs, a prebuilt library so no build needs Zig) + **portable-pty 0.9**. `pb-term` runs on it: Ghostty's key and mouse encoders, except where xterm's bytes differ with no keyboard protocol asked for | Stable C interface, maintained with Ghostty, with its own key and mouse encoders; changed on 2026-12-28 from alacritty\_terminal (#349) on the owner's call |
| D4 | **App + daemon** (`patchbayd`) + **CLI** (`patchbay`). The daemon starts on first use. | Agents outlive the window; CLI for free; remote daemon later |
| D5 | M0: the daemon owns PTYs behind `TerminalHost`. M2: a per-terminal shim (dtach-style, reattachable) that carries its terminal's run token (`PATCHBAY_TOKEN`, #218). Not tmux. | One decoder, exact rendering and replay |
| D6 | **JSON-RPC 2.0 over a Unix socket**, with subscriptions (no polling) | Same shape as LSP, MCP, ACP; debuggable with `socat` |
| D7 | Hooks reach Patchbay through a command hook, `patchbay hook <event>`, by absolute path. Each hook has a fixed policy for when the daemon is unreachable. | No open port; blocking hooks can't wait on a disk queue |
| D8 | **SQLite (WAL) event log** is the source of truth; state tables are rebuildable projections. Workflows: `.patchbay/workflows/*.toml`, committed. Handoffs: in the workdir, git-excluded, copied into the log. Secrets: macOS Keychain. | History, stats and replay for free; minimal PRs |
| D9 | Recordings: **raw byte log** per terminal (seq, time, bytes), zstd when the terminal exits, keyframes for seeking, asciicast v2 as export. Kept 30 days. | asciicast stores UTF-8 strings, so it can't replay raw bytes exactly |
| D10 | Workflow format: **TOML** + JSON Schema. A workflow's fingerprint is the hash of its content, excluding `[layout]`; its id is the file stem. A script's fingerprint is the hash of its content. | Diffable; moving a step changes nothing |
| D11 | Engine = **decider plus wants**: `decide(state, cmd) -> Result<Vec<Event>>`, `evolve(state, event) -> state`, `wants(state) -> Vec<Want>`. Pure, in `pb-core`. The log stores events (inputs and decisions), never effects. The daemon makes each want true, harmlessly if it already is, and reports back as commands. Startup and recovery are the same: fold the log, then make the wants true. | Given/when/then tests; replay; determinism; crash-only recovery with one code path |
| D12 | Run completion rules: see Runs and handoffs | — |
| D13 | Harnesses: **Claude Code (M0)**, Codex (M1, after a spike), ACP (M2). The adapter trait is designed against all three. | Claude Code has the richest hooks |
| D14 | Interactive **PTY + hooks** by default; per-step `mode = "headless"` opts out. Patchbay answers the harness's questions and permissions through blocking hooks, so a person can answer in the queue or by typing in the terminal. A workflow step's interactive run ends, and its terminal is killed, once its `Stop` passes the handoff gate with a valid handoff, end steps included; the recording stays, and Continue resumes the session with `--resume`. A session phase's run is one turn of the Conductor (D53): it is done when the turn ends, and the Conductor's terminal stays. The Conductor's and shell tabs' terminals are patch terminals (D54), not a run's, so no handoff gate ends them. | The terminal is always the person's; answers stay calls, not keystrokes |
| D15 | Permission hook timeout 24h. A step's `permissions` (allow, ask and deny lists) compile into the harness's own rules in the per-run settings, so only what they leave reaches the queue. Idle is a status, not an ask. | The queue is the one place you answer; the harness already filters |
| D16 | Device packages v1: **TOML manifest + script** (JSON in/out). v2: **WASM** (WIT, wasmtime). | Easy for agents to write; v2 sandboxes |
| D17 | Dual **Apache-2.0 / MIT**. Repo `kcne/patchbay` is private until stable. | — |
| D18 | **TDD and CUPID** from day one | — |
| D19 | Built locally in Claude Code through stage skills: `plan` → `build` → `qa` → `inspect` → `resolve`. `/ship <issue>` plans with the human, then `just ship-stages` (`cargo xtask ship`) runs each later stage as a fresh headless `claude -p` in the issue's worktree; `resolve` opens the PR. One PR per issue, one open at a time. Actions run CI and the PR review agent, and build the prebuilt libghostty-vt release when started by hand. | Human in the loop; nothing reviews its own work; low cost |
| D20 | Claude Code gets Patchbay's hooks and statusline per run via `--settings <file>`, and Patchbay's **plugin** (its hooks, MCP server and skills) via `--plugin-dir`. `~/.claude` is never edited. The user's own hooks still run, so Patchbay detects and shows them. | Nothing to undo; no surprises |
| D21 | **Ports live with their adapters.** Each adapter crate defines its trait and ships an in-memory fake behind a `fake` feature. `pb-core` has no ports. | The decider emits effects; it never calls I/O |
| D22 | **Edges route on outcomes** (`on`). Every step has `max_runs` per phase (default 3); entering it once more opens a `next` ask (`cap`). Only a person goes past a cap: an automatic answer that would is refused. Phases are capped the same way: a workflow's `max_phases` (default 1, counting the patch's first phase) bounds how many phases of it a patch has, a session counts as its own kind apart from any workflow whatever its id, and a patch has at most 10; only a person follows up past either. An outcome with no edge is an end (D36). | Route steps have more than two exits; every graph is finite, with no search for loop edges; automatic work stays bounded without a budget |
| D23 | **Handoff gate cap:** at most 2 blocks per run, counted across its terminals, for missing handoff sections or a route step's missing outcome; then the agent may stop and a `next` ask opens (`no report`). A headless run is refused at its `Stop` hook, which `patchbayd` answers over `run.hook` (#218); once the cap is spent the stop goes through and the exit records the one pass. `patchbay report` still refuses while `$PATCHBAY_HANDOFF` is missing or empty, so it works with the daemon down, and a Continue with no text on a `no report` ask sends "Your handoff is missing: write it to $PATCHBAY_HANDOFF, then report." | Claude Code caps Stop blocks only at 8 in a row |
| D24 | **Workdirs.** A patch works in one workdir from a provider: `worktree` (the default in a repo; branch `pb/<patch-name>`, or an existing branch the start names to reuse, checked out in a fresh worktree and refused while another worktree, such as an open patch's, holds it; under App Support in `worktrees/<repo-dir>-<hash6>/<patch-name>`), `copy` (an APFS clone) or `dir` (a new folder, or an existing one in place: chosen explicitly at start, locked to one patch, with a restore point first). The path is fixed when the patch opens. Handoffs live in `.patchbay/handoffs/`, excluded in `$GIT_COMMON_DIR/info/exclude` for worktrees; deleting the workdir first copies them to `<data>/patches/<patch>/handoffs/`. | Projects without git or from scratch; no changes to the user's committed files; Claude Code finds sessions by directory; one patch per workdir keeps diffs, review and Rerun its own, and reusing a branch lets a new patch pick up a closed patch's PR (owner, 2026-12-23) |
| D25 | **Events are versioned** (`type` + `v`). `pb-store` upcasts old versions on read; stored events are never rewritten. `PatchOpened` v1 gained the worktree's `repo` and planned `path` in place (#189), before any real log existed; so did `PhaseStarted` v1's workflow when a step's `skill` gained its source (#205). `PatchOpened` v1 also gained `name` in place (#240): a stored one without it reads its name from the branch's `pb/<name>`, else the patch id; and its `workdir` a second kind in place (#457): `reused-branch`, a worktree on a branch that was there before the patch, next to `worktree`. | Schema can evolve without rewriting history |
| D26 | **Docs stay lean.** Markdown in the repo: `README.md`, `CONTRIBUTING.md` and `SECURITY.md` for people arriving at the open-source repo, `ARCHITECTURE.md`, `VOCABULARY.md`, `CLAUDE.md` (`AGENTS.md` is a symlink), `.claude/skills/*/SKILL.md`, and the commands of the checked-in Claude Code plugin, `plugin/commands/*.md` (they are the plugin's code, not docs). No ADR folder. Protocol and formats are documented by JSON Schema and rustdoc. | Fewer files to drift |
| D27 | **The plan lives on GitHub.** Milestones M0–M3; epic issues with native sub-issues; blocked-by links; a Projects board with Status (Todo, Ready, In progress, Review, Done), Workstream (Engine, UI) and Size (S, M, L). Issues are self-contained: spec, types, acceptance test names; how far ahead they are written is D33. Open questions are settled by the issue that needs the answer, which edits this table. | One place to see what's next; agents need no private links |
| D28 | **Two workstreams.** Engine and UI run in parallel. The UI workstream starts once `pb-proto` lands, against a mock daemon. | UI and protocol meet early |
| D29 | **CI split.** ubuntu runs fmt, clippy and nextest for non-UI crates, and e2e in a job of its own on every PR. macOS runs `pb-theme`, `pb-term` and `pb-ui`, only when those paths change or on `main`. | Private-repo macOS minutes cost 10x |
| D30 | **Design system port by screen.** Components are ported to GPUI when a milestone's screens need them. Each component issue carries its rules, its props as the Rust API, and its tokens. A gallery binary in `pb-ui` shows every ported component for comparison with the design previews. | Screens ship first; the design stays exact |
| D31 | **Patchbay naming everywhere.** RACK was the design codename; code, crates and the design system use Patchbay. | One name |
| D32 | **One vocabulary.** `VOCABULARY.md` names every Patchbay concept: one concept, one word, in code, UI, protocol, docs and issues. When anything else names a concept differently, `VOCABULARY.md` wins and the other place is fixed. A new term goes into it in the PR that introduces the term. | Agents and humans read the same words; crates, UI and issues don't drift apart |
| D33 | **Plan two epics ahead.** Detailed sub-issues exist only for the current and the next epic. Epics further out stay mid-level: goal, shape, key decisions, done when. When an epic becomes next, its sub-issues are written against the code as it is then. | Issues written weeks ahead drifted from the code and the vocabulary within days, and agents read stale detail as spec |
| D34 | **Walking skeleton first.** Before RPC, the store and the UI, `patchbayd start <workflow> "<brief>"` carries a patch in the foreground: a worktree workdir, shell steps, reviews answered in the terminal, and headless Claude Code (`claude -p`) steps (so a step there needs `mode = "headless"`; an interactive one fails its run), with events as JSON lines in `<data>/patches/<patch>/log.jsonl`. The loop lives in `pb-daemon`; the patch actor later wraps it behind a channel. SQLite comes with the daemon's store when it needs queries and subscriptions. The Claude Code hook contracts are proven by a spike before the adapter is built. *Superseded by D52 (#250): `patchbayd start` and `patchbayd resume` are gone; `patchbay` starts and answers patches over the daemon's socket.* | Something usable early, so Patchbay's own development runs on it; every later layer is built against something that runs; the riskiest assumptions are tested first |
| D35 | **Automatic answers come from clients.** The core has no answer policy and no budget. Rules and the **orchestrator** (a long-lived agent that gets the ask, the handoffs and the log) are RPC clients (D47) that answer asks with their own `by`, bringing their own limits. The core bounds them with one rule: only a person goes past a run cap or a phase cap (D22). | A person who answers needs neither; automation stays bounded and replayable without a policy engine in the core |
| D36 | **Outcomes are reported where they matter; a `success` end finishes.** An agent step's run is done when its turn ends (in a workflow, with a valid handoff; a session run's handoff is its last reply), with outcome `success` unless the agent reports `fail`. A route step's agent must report one of the step's custom outcomes, through the MCP `report` tool (or `patchbay report`, which checks the name against the run's outcomes in `PATCHBAY_OUTCOMES`). Shell exit codes give theirs; a review (D46) adds `changes`. An outcome with no edge is an end. A `success` end **finishes** the phase: the patch shows `finished` and nothing joins the queue; the person looks when they like, then Continues, follows up or closes. Any other end opens a `next` ask, why `ended(outcome)`. Validation notes an unrouted outcome (info `UnroutedOutcome`) and never rejects it. | Checks after a step decide pass or fail better than the agent's own word; only routing needs a structured choice; a finished agent needs a look, not an answer, as in Claude Code |
| D37 | **A run continues across terminals.** A run is pending, live, exited or done. **Interrupt** is the harness's own (Esc, `turn/interrupt`, `session/cancel`): the turn ends and the run stays live, waiting in its session. A run whose process ends before it is done is **exited**: Continue starts its next terminal on the run's harness session (`SessionBound{session, harness, version, cwd}`), from the run's own workdir; one that never bound a session starts afresh on a new session id, with the text as its note. A done run never runs again: Continue on a done run, or an edge with `session = "continue"`, spawns a new run of the step on the same harness session, so the conversation goes on as in the harness. A session is forked only when two runs would hold it at once (fan-out, M2). Limits are the harness's first (Claude Code waits out a reset in its TUI); the patch setting **continue after the reset** covers what the harness won't, at most twice in a row. | One resume path for every harness; the harness keeps what it does best; runs stay immutable and run counts honest; one conversation per step, as the person knows it from the harness |
| D38 | **A patch is phases, each run by a driver; everything that waits is an ask.** A phase is one **driver** carried out on the patch: a **session** (the patch's Conductor does the work, D53: one agent conversation and no graph, the default for a plain prompt, its runs `p1/session#1`, `#2`… the turns sent to the Conductor, on its session), a **workflow** (a graph, stored in full and pinned to its fingerprint, D10), or later a script (D44). Swarms, the orchestrator and A2A come as drivers, capabilities or clients (D35, D44, D45), never forced through a graph. A phase starts from the brief or the patch's newest valid handoff (by run `seq`, from any phase; the brief when no run left one), recorded as its `origin`. Run caps count per phase, so a Follow up starts with every cap full; a session phase has a step's cap, which bounds only automatic Continues. **Continue** needs no open ask: on a finished phase it is the person's next message. When a phase can't go on, the patch opens a `next` ask, a **decision point**, with a `why`: `ended(outcome)`, `cap`, `exited`, `limit`, `no report`, `failed(effect)` (the daemon couldn't make a want true: `failed(workdir)`, `failed(restore)` and `failed(run)` for now; every action but Close on it counts as a retry, 3 times automatically per patch, then only a person; on a `failed(restore)` ask Continue and Rerun from start retry the restore, on a `failed(run)` ask Continue tries the same run again, and the other actions leave the never-started run behind) or `reopened` (someone reopened a closed patch; the ask is about its last run). Every action is legal on every `next` ask, with no options table and no suggestions: **Continue** (text to the step's last session), **Rerun** (a new run in a fresh session, or on a session phase a new turn of the Conductor's, the text as its note, optionally from the restore point where the step last started) and **Go to step** (route by hand) stay in the phase; **Follow up** (another driver: a session on the Conductor with a prompt, the repo's `ship`, or any workflow) and **Close** leave it and write `PhaseEnded`; the ask's exited run is done with no outcome first, so an ended phase has only done runs. A Follow up's text is the new phase's `input` and its first run's first message; `Answered` records the driver's kind (a workflow's id, or session) and `PhaseStarted` pins the driver in full. At most one `next` ask is open. An answer is a choice, text or both, with an action on a `next` ask (`Answered{choice?, text?, action?, by, via}`). **Follow-ups go to the Conductor:** what the person writes after a step or a phase goes to it, and it answers, Continues the right step, or starts a new phase only when asked ("run ship-light again"); the Follow up dialog stays as a shortcut. | The workflow is offered, not imposed; new topologies plug in as drivers; follow-ups without new patches; one shape of waiting; the person judges in words, and the agent writes its own suggestions in its handoff |
| D39 | **Close ends a patch; endings are workflows.** Close records `done \| dropped` and `keep \| delete`; deleting is final and at once: the `Cleanup` want holds from the Close until the daemon reports `WorkdirRemoved`, and a patch closed with `delete` cannot be reopened. When the workdir holds unfinished work (uncommitted or untracked files, commits no other branch has, a lock) the daemon asks "delete anyway?" before the Close is recorded; the answer is never stored. A closed patch with `keep` can be reopened. A reopened patch carries on in the phase it closed in, so that phase ends again on the next Close or Follow up, with another `PhaseEnded` for the same number. Anyone may reopen, but only a person reopens a patch already reopened 3 times by anyone else (D43). A closed patch takes no other command, except that one closed with `keep` can have its workdir deleted later (`patch.close` with `delete`; it asks first the same way). A finished patch whose branch has landed in the repo's default branch (a fast-forward, a merge commit, or a squash or rebase merge: merging the branch in again changes nothing) and whose workdir holds no uncommitted files or lock closes itself `done delete`, `by` Patchbay, `reason` landed (every other close's reason is asked); once its workdir is gone it is forgotten, and a daemon stopped before that forgets it when it starts. The daemon checks when the patch finishes, when it starts, and every 5 minutes while a finished patch is open, after fetching the default branch from `origin`: a repo with no `origin`, or one without that branch, is checked as it is, quietly; a fetch that fails is logged and skipped; a fetch is killed after 60 seconds or when the daemon stops, which never waits on it. `patch.forget` forgets any other closed patch whose workdir is gone. Forgetting removes its log, its recordings and its `refs/patchbay/<patch>/` restore points; nothing is recorded. PRs, commits, reports and published outputs are workflows; the repo config names the `ship` follow up. `discard` is no outcome. | The core stays free of git and GitHub; every ending composes the same way |
| D40 | **Restore points as private refs.** The daemon commits the workdir, untracked files included, when a run's first terminal starts and when the run exits or is done, under a private ref in the workdir's own repo (`refs/patchbay/<patch>/<run>/start` and `/end`), the way `git stash create` does: no branch moves and no history is added. Handoffs, ignored files and large untracked files are left out. Restore points ride on the result commands. They give the review page a diff per run, and Rerun can restore to where its step last started. A `dir` workdir outside git, or in a folder its repo ignores, gets a private repo beside it, only in those cases. | A diff per run for review; an undo that also covers bash changes, which the harness's rewind misses; no shadow repo to keep in sync |
| D41 | **Fan-out is a nested block.** A `fanout` step holds its lanes and its join (`pick` or `merge`). Runs are keyed `(lane, step, n)`. Lanes never open `next` asks; a lane that can't continue fails under `on_lane_fail`. An interrupt reaches every live run. | Sound by construction, with no bracket matching; fan-out without reshaping facts |
| D42 | **Services and outputs.** Patchbay runs no workdir environment of its own: no setup, teardown or `$PORT`. A repo that needs one (copy `.env`, install dependencies, create a database) does it in its workflow's first step, recorded and watchable, failing through its edges; agents pick their own ports. A workdir that can't be made opens a `next` ask, why `failed(workdir)`, which holds the want back, as does a `reopened` ask on a patch closed before its workdir was made; Continue, Rerun, Go to step and Follow up retry it, 3 times automatically per patch, then only a person, and the first run, Go to step's step or else the start step, takes the answer's text once the workdir is ready, after a Follow up's text for a Continue or Rerun. `[[service]]` runs a process with a readiness check for the length of a phase, recorded like a terminal (later). A step's `outputs` name the files it produces; the patch lists them. | An environment is just a step, so it needs no machinery of its own; tests against a running server; endings that are files |
| D43 | **Two properties.** Bounded automatic work: every automatic transition lowers the remaining run caps, the remaining phases (`max_phases` per workflow, 10 per patch), the remaining automatic reopens (3 per patch), the remaining continues after a reset or the remaining automatic Changes (3 per reviewed run without `rounds`), and only a person goes past a cap. Progress: `wants` is never empty for an open patch, unless a person paused it (a paused one wants only its open asks, and a pause is an event, so it survives a restart) or its phase finished (D36: it waits for the next message); a closed one wants only its `Cleanup`, or nothing; a phase of peers ends when it goes quiet, and a deadlock opens a `next` ask. Both are property tests; recovery is tested by deterministic simulation. | They justify every limit in the design |
| D44 | **Topologies: five primitives, three drivers, two capabilities.** Every run is spawned (`RunSpawned{key, parent?, spec, by}`), and keys are paths, so runs form a tree. A phase is driven by a **session** (D38), a **graph** (TOML) or a **script** (M2; replayed from the log; its API follows Claude Code's workflows, plus `ask`). An agent step can be given `spawn` (start and await child runs) and `message` (send to and receive from other runs) through Patchbay's MCP server. Every spawn, message and answer is an event. Spawns and messages have caps on depth, children and concurrency. A spawn chooses `workdir: shared \| isolated`. | Orchestrator-workers, hierarchies, teams and scripted fan-outs on one core, all replayable |
| D45 | **A2A at the boundaries.** A remote A2A agent is a harness: its task states map onto run states and asks, its artifacts onto outputs, a follow-up message onto Continue. Patchbay can serve A2A: saved workflows as skills on an Agent Card; an incoming task opens a patch, and its asks become `INPUT_REQUIRED`. Runs inside Patchbay message through events, not A2A. | Composes into larger systems without making local agents speak a protocol they don't |
| D46 | **Review is a setting on any step.** `review = { by = "human" \| "judge", rounds?, scope = "run" \| "phase" }` on a step; a per-patch switch at start comes with #177. A reviewed run that passes its stop (or a shell step's exit) isn't done: it waits on a `review` ask on the review page (handoffs, a diff per run, the checks' results), its terminal still open, and `ReviewRequested` holds the outcome, handoff and restore point it will end with; a later valid stop refreshes them. Approve finishes it with its own outcome. Changes continues the same run with the comments as its next message (typed into its terminal, or its session resumed; typed ones count once Claude Code's `UserPromptSubmit` says it took them, with Enter pressed again until then unless they are a slash command, whose dialog it could answer, and after 30 s, or at once when Claude Code asks a permission or a question meanwhile and no person typed into the terminal, the terminal ends and the session is resumed with them), up to `rounds`, then ends it with outcome `changes`; without `rounds` it goes on until approved, but past 3 automatic Changes only a person asks for more (D43). Changes fresh starts the step over in a new run with the comments as its note. An `on = "changes"` edge, or a shell step, ends the run with `changes` instead of continuing. There is no `review` step kind. | One review mechanism for any step, turned on per step or per patch; the agent keeps its context; review is the screen Patchbay is judged by |
| D47 | **Every surface is a client.** The daemon's RPC is the only API. The app, the TUI (D52), the CLI, the MCP server (`patchbay mcp`, for Claude Code, Codex or any MCP host), a Claude Code plugin and the A2A server are clients of it, and no feature lives in only one. `initialize` carries a run token (a **worker**: `run.*` for its own run), the user's session (an **operator**), or a read-only token (an **observer**: patches, asks and History, no answers). Reading natural language is the client's job. An answer needs no per-answer confirmation: the plugin pre-allows `answer`, and an agent may answer on the owner's behalf; a worker never answers its own run's asks. CLI commands in M0; the operator MCP server and plugin in v0.1, where `patchbay mcp` refuses every action inside a run (`PATCHBAY_TOKEN` set); the three scopes come in M1. The exceptions are a patch's Conductor (D53), whose actions on patches are allowed on its own only, which can also start new ones, and are recorded `by = conductor`, and the main Conductor (D56), which acts on any patch and is recorded `by = main-conductor`. | Usable from the terminal and from Claude Code before the app; a worker can never act as an operator |
| D48 | **Remote is a daemon elsewhere.** The daemon runs where the agents run: on the Mac, or on a Linux machine in the cloud. Clients reach it over a byte stream: the Unix socket locally; remotely first `ssh <host> patchbay proxy` (stdio bridged to the remote socket; SSH login authenticates the operator), then pairing tokens over a private network, then an outbound relay for phones. RPC frames assume nothing about the transport. The app never reads the daemon's filesystem: paths, files, diffs and handoffs come through RPC. The daemon and the CLI stay Linux-clean, with macOS specifics behind ports (D21). | Many people run agents in the cloud; the client is a window, as in Orca and Zed; nothing to undo later |
| D49 | **Harness primitives first.** Patchbay reuses each harness's sessions, interrupt, live steering, rewind, limit waits, permission rules and questions, and adds only what no harness does: the graph, handoffs, run caps, restore points, workdirs, the review page and one queue. A step runs a **skill** (a `SKILL.md`, portable between Claude Code and Codex when it keeps to the shared frontmatter), a prompt, both (the prompt is the skill's arguments) or neither (a bare session the person types into). Patchbay reaches the agent through one plugin per harness, passed per run: hooks to observe and answer, the `patchbay` MCP server (`report`, earlier handoffs) and skills. | Parallel-agent tools users keep are thin wrappers over the harness; the harness's own primitives keep improving for free; Patchbay's value is less to review, not more agents |
| D51 | **A step's skill names its source.** `skill = "<source>:<name>"`: `project:` is the repo's own skill, `library:` the person's skill library (`~/.patchbay/skills/`, shared across projects and harnesses). A bare name or an unknown source fails to load. The adapter runs exactly the selected skill; for Claude Code through a per-run plugin, called as `/patchbay-worker:<name>`. Third-party skills (a harness's plugins) are a later source, listed by each harness adapter; the text after the first `:` leaves room for `plugin:<plugin>:<name>`. | Today the harness runs whichever skill of that name it finds first; a source makes the run reproducible and lets one skill serve every project |
| D52 | **M0's surface is a terminal UI.** `patchbay tui` (crate `pb-tui`) is an RPC client like any other (D47): patches, each workflow's steps and runs, live run output from recordings, and the ask queue. `patchbayd` runs in the background on its Unix socket and owns every open patch: Tokio serves clients, and each patch is an actor on its own blocking thread. A person can stop a patch; it stays stopped across restarts until resumed. The foreground `patchbayd start`/`resume` gave way to `patchbay start` and `patch.resume` (#250): `patchbayd`'s one command is `serve`. The GPUI app follows in M1 over the same protocol. | Dogfooding needs a surface now; a TUI costs a fraction of the app and proves the protocol the app needs |
| D53 | **Every patch has a Conductor.** One harness session owns the patch for its whole life, across phases, and is the patch page's first tab: the chat the person talks to. On a session phase it does the work: each turn sent to it is a run (`p1/session#1`, `#2`…) on its session, with restore points as before (D38, D40). On a workflow phase it directs: step runs do the editing, and it is told not to edit files. It acts like the person only when the person or its first message asks: it reads status, handoffs, diffs and recordings through Patchbay's MCP tools, and can answer asks, Continue, Rerun, Go to step, Interrupt and start a phase, on its own patch only, each recorded `by = conductor` (D47). It can also start new patches, with any driver: each is an ordinary patch with its own Conductor, records its **parent** (the patch whose Conductor started it), and gets the brief alone, not the parent's uncommitted work. A patch with a parent can't start patches: one level, so nothing multiplies on its own. It has no autonomy of its own. What the person writes after a step or a phase goes to it (D38). It hears of a workflow through short **milestone notes**: a step started, a step finished (with its outcome and handoff), an ask opened, a phase ended. Nothing is typed for them: a hook of its `claude` waits on the daemon and wakes it with the notes that came, as a turn of its own once it is free, so a draft or a picker the person has open stays as it was ("Waking the Conductor", § Harness adapters). A note is not the person: on its own it is no reason to act or to answer an ask, and the daemon holds that: from a note that wakes it until the person types in its terminal, it refuses the Conductor's `patch.start`, `patch.continue`, `patch.follow_up`, `patch.interrupt` and `ask.answer`, whatever its memory, the project's instructions or the brief say. Reading and naming the patch stay. A prompt the Conductor scheduled itself, by a cron job or `/loop`, is not the person typing; nor is a message or notice from another Claude session, or Claude Code going on by itself after a usage limit. A note its `claude` takes into a turn the person started is part of that turn, and a Conductor reopened on its session starts held, as `--resume` brings its cron jobs back. A patch whose first phase runs a workflow with a prompt or skill in its `[conductor]` table is not held, in any of its phases, since that opening message may say what to do on a milestone; what a later phase's workflow has there changes nothing. A workflow's optional `[conductor]` table sets its harness, model, effort, milestones, and skill or prompt; without one it is Claude Code with the person's default model and gets every milestone. Its first act is to title the patch (3–6 words) through a tool, `PatchTitled{title, by}`; until then the patch's row shows the brief's first line, and a title the person set is never overwritten. | One conversation that knows everything the patch did; follow-ups need no dialog; a session patch is Claude Code as people already use it |
| D54 | **Patch terminals.** A patch's Conductor and shell tabs run in terminals that belong to the patch, not to a run (the main Conductor's belongs to the daemon, D56). `TerminalOpened{terminal, kind: conductor \| shell, session?}` and `TerminalClosed{terminal}` record them, and the Conductor's `SessionBound` lets it resume with `--resume` after a daemon restart. They are recorded like every terminal (D9) and take `terminal.input`, `terminal.resize` and attach by subscribe; they have no run key, no restore points and no handoff, no handoff gate ends them (D14), and run caps don't count them. A **shell tab** is a plain `$SHELL` in the patch's workdir, on its branch, which the daemon spawns over RPC (`terminal.open`, `terminal.close`), never the app (D47, D48); it lives until its tab or the patch closes, and outlives an app quit. There are no agent tabs. `TerminalKind` gains `Conductor`. | A shell beside the agent without leaving Patchbay; terminals the daemon owns work for a remote daemon too, and stay recorded |
| D55 | **The app window is a dock.** A fixed set of widgets (Patches, Terminal tabs, Asks, Graph, Handoffs, Changes, Links, Devices) that the person shows, hides, resizes and drags between the left, right and bottom docks, the patch page included; one layout for the whole app, saved as JSON in the app's data folder, and View → Reset layout restores it (a layout file to edit by hand comes later). The layout holds widget **instances**: a kind, a place, a scope (follows the selected patch, all patches or one repo, or pinned to one patch) and the kind's own settings, opened from the widget's ⋯; View → Add widget adds another instance of a kind with its own settings. Defaults: Asks covers all patches, Handoffs, Changes, Links and the graph follow the selected patch. Widgets the person builds or installs come later (their own epic). The docks are the sides of one split tree, not the library's side docks, whose lone panel can't be dragged out; so columns keep their share of the window as it resizes. A layout that can't be read starts the default, keeps the file as `layout.json.bak` and says so; a widget a newer build adds appears in its default place. **Patches** is a tree: Repo → Patch, a patch row showing its workdir and only what runs now (the workflow and step, or the session's run), no phase rows; nothing expands or re-sorts on its own (repos A→Z, patches newest first, pinnable and draggable), and a collapsed row carries its children's state. Filters: All, Needs you, Running, Failed and History. The **Graph** shows a workflow phase's steps as node cards, opened from a one-line footer under the terminal that shows each step as a pill; a Graph tab in the patch page comes with the workflow editor. The patch page has no header bar: its top row is the terminal tabs, the Conductor first. A lean **toolbar**, in the row of the traffic lights: the open patch's repo, title and branch (a click copies the branch), or `Patchbay` with none open; the daemon link's state while it is down; and Asks ⌘K with the count of open asks, only while no Asks widget is on screen. New patch (#428), Open in… (#437) and later actions are added by the issues that build them; everything else lives in the macOS menu bar and ⌘K. **Tabs** above the terminal: the Conductor first, then live runs' terminals, which come and leave with their runs (an LED, amber on an open ask; on a session patch the turns are the Conductor's and get none), then shell tabs (the title the terminal sets) and `+` (New shell ⌘T, Open in Ghostty). A run tab leaves when its run ends, unless it is the one picked, which stays, marked ✓ and read-only, until another is picked; a run that is over, opened from the graph or the Runs list, shows in one italic **preview tab** at the end. Selection and focus never move on their own, and splits come later through the dock. The main diff is the patch's **final diff**, the workdir against its base branch, uncommitted changes included, openable any time; per-run and per-step diffs sit behind a toggle (D40 unchanged). Commit, Push and Create PR send a request to the Conductor; merge is a link to the PR, never a button. **History** is the person's prior (closed) patches, searchable, each opened read-only (the Conductor's transcript, the final diff, the handoffs); the tree shows open patches, and its History filter the closed ones. | The app felt bare day to day; a dock is the layout people know from their editor; most people review the final result, not each run |
| D56 | **One main Conductor per daemon.** One harness session that belongs to no patch, for work across every patch and repo: it starts patches, shows the open asks and acts on any patch, only when the person asks, and each action is recorded `by = main-conductor`. It dispatches: it is told not to edit files, its directory is one in the daemon's data folder, and the work happens in patches, each still run by its own Conductor (D53). It is not a person for caps (D22) and has no autonomy of its own. It can't delete unfinished work or forget a patch: those stay the person's. It opens when first asked for (`conductor.open`), not at daemon start, resumes its session on the first open after a daemon restart or after its program ended, and `conductor.close` ends it so the next open starts a fresh one. Its terminal is recorded like any other (D9), and its events (`TerminalOpened`, `SessionBound`, `TerminalClosed`, `ConductorClosed`) go in a log of the daemon's, `<data>/daemon.jsonl`, not a patch's. It gets no milestone notes. | One place to start work and ask what needs you, across repos; one per repo would split the ask queue |

## Process model

One daemon per user owns every agent on its machine, so agents keep running when the window closes. The machine can be a remote host (D48): the agents, hooks, workdirs and recordings stay beside its daemon, and clients connect from elsewhere. The app, the CLI and the MCP server are thin RPC clients (D47); agents reach the daemon only through `patchbay hook` and, as workers, `patchbay mcp`.

```
┌──────────────┐  JSON-RPC (unix socket)  ┌──────────────────────────────────────────────┐
│ Patchbay.app │ ◀──────────────────────▶ │ patchbayd  (one per user, starts on use)     │
│ GPUI, RPC    │  requests + subscriptions│                                              │
└──────────────┘                          │  patch actors        engine (pb-core, pure)  │
┌──────────────┐  JSON-RPC                │  harness adapters    store (SQLite events)   │
│ patchbay CLI │ ◀──────────────────────▶ │  TerminalHost (PTYs) git (workdirs, diffs)   │
└──────▲───────┘                          └──────────────────────▲───────────────────────┘
       │ patchbay hook <event>                                   │ PTY
┌──────┴──────────────────────────────────────────────────────────┴──┐
│ agent in a PTY: claude, codex, ACP agent                            │
└─────────────────────────────────────────────────────────────────────┘
```

- **Startup:** the app or CLI connects; if the socket is missing it spawns `patchbayd serve --detach` and retries with backoff for up to 2 s. A lock file enforces one daemon per user. At startup the daemon folds every patch log and carries each open, unpaused patch, and each closed one whose workdir removal a stop cut short, so a restart finishes that cleanup (D11).
- **Shutdown:** the daemon stays up while any patch is active, and exits after 10 minutes idle with no clients (a setting).
- **Logs:** `~/Library/Logs/Patchbay/patchbayd.log` (JSON, `tracing`; spans `patch{id}` > `run{key}`), or `$PATCHBAY_HOME/patchbayd.log` when `PATCHBAY_HOME` is set. Not detached, the daemon also prints plain `warning:` / `error:` lines on stderr.
- **Notifications:** on macOS the daemon shows a notification (through `osascript`) for each ask as it opens, never for asks read back from the log at startup. `PATCHBAY_NOTIFY=1` turns them on and any other value off, until Settings exist; with no setting, a daemon whose `PATCHBAY_HOME` is set shows none, so a test run never does. The log's first lines say which.
- **Sleep:** while a run is working (it waits for or has a terminal, no open ask is about it, and its patch isn't paused), the daemon on macOS holds a `caffeinate -i -w <its pid>` child, so the Mac doesn't idle-sleep: the display may still turn off, a closed lid or Sleep still sleeps it, and `-w` ends the child if the daemon dies. `PATCHBAY_CAFFEINATE` names another program, or none when empty.
- **Data:** `~/Library/Application Support/Patchbay/` holds `patchbay.db`, `patches/` (each patch's log as JSON lines in `patches/<id>/log.jsonl` until the store lands: each event is appended before anything acts on it, so a torn last line, from dying mid-write, is dropped on read as if the daemon had died a moment earlier; any other malformed line is an error naming it, never skipped), `recordings/`, `worktrees/`, `devices/`, the daemon's own log `daemon.jsonl` (the main Conductor's events, D56; read and appended like a patch's) and `conductor/`, the folder the main Conductor runs in.

## Crates

A Cargo workspace (edition 2024, MSRV pinned in `rust-toolchain.toml`) of 14 crates. The **May depend on** column is the dependency rule, enforced in CI by `cargo xtask check-deps`. Each port trait lives in the crate that implements it, with an in-memory fake behind a `fake` feature (D21).

| Crate | Job | May depend on | Ports it owns |
| --- | --- | --- | --- |
| `pb-core` | Domain types, workflow model + validation, decider, autonomy rules. No I/O, async runtime, GPUI or SQLite. | nothing internal | — |
| `pb-proto` | JSON-RPC types, generated JSON Schema, protocol version | `pb-core` | — |
| `pb-store` | SQLite event log, projections, migrations, event upcasters | `pb-core` | `Store` |
| `pb-git` | Workdirs (git worktree, APFS copy, plain dir), branches, diff/stat, merge, restore points under private refs; shells out to `git` | `pb-core` | `Git` |
| `pb-pty` | Terminals in PTYs (portable-pty; shim in M2), recorder | `pb-core` | `TerminalHost` |
| `pb-harness` | `claude/` (M0), `codex/` (M1), `acp/` (M2); the per-run settings and plugin (hooks, MCP server, skills) | `pb-core`, `pb-proto` | `Harness`, `LimitSource` |
| `pb-devices` | Device manifests, parameter model, device package script runner | `pb-core` | `DeviceRunner` |
| `pb-daemon` | `patchbayd`: RPC server, patch actors, wiring | every library crate except `pb-ui`, `pb-term`, `pb-theme` | `Clock`, `IdGen`, `Keychain` |
| `pb-client` | The connection to `patchbayd` that the CLI, the TUI and later the app share: socket, spawn, calls, pushed events, resubscribe after a break. Blocking (std socket, one reader thread) | `pb-proto` | — |
| `pb-tui` | `patchbay tui`: the patches list and the ask queue, live, in a terminal (ratatui). `patchbay attach`'s passthrough: a run's terminal, raw, in the person's own | `pb-proto`, `pb-client` | — |
| `pb-cli` | `patchbay`: hook and statusline shims (`statusline` shows the open asks, `--then-user` then the user's own line), recording export, `init`, `start`, `status`, `watch`, `asks`, `answer`, `rename`, `tui`, `attach`, `report`; `mcp` from v0.1 | `pb-proto`, `pb-harness`, `pb-client`, `pb-tui` | — |
| `pb-theme` | Generated from `tokens.json`: Rust consts + gpui-component theme | nothing internal | — |
| `pb-term` | `libghostty-vt` state → GPUI element | `pb-theme` | — |
| `pb-ui` | Patchbay.app views and components. Talks only RPC, through two daemon connections `pb-client` holds: one for typing and resizes, one for the rest. | `pb-proto`, `pb-client`, `pb-theme`, `pb-term` | — |

**Tools:** `tools/fake-agent` (scripted agent firing hook events from YAML) · `tools/mock-anthropic` (scripted Messages API for e2e) · `tools/mock-daemon` (serves scripted `pb-proto` events on a socket, so the UI workstream runs without the real daemon) · `tools/tokens2rust` (codegen for `pb-theme`).

**Other top-level paths:** `ARCHITECTURE.md` (this doc) · `CLAUDE.md` + `AGENTS.md` symlink · `design/tokens.json` (design tokens, input to `tokens2rust`) · `schema/` (generated JSON Schema) · `.claude/skills/` · `.github/` · `.patchbay/` (dogfooding from M1).

## Protocol

JSON-RPC 2.0 as newline-delimited frames, over any byte stream: the Unix socket locally, `ssh <host> patchbay proxy` remotely (D48). Every connection starts with `initialize { client, protocol_version, token? }`, answered with `{daemon_version, protocol_version}`; another protocol major is refused with `version_mismatch` naming both versions, a different `daemon_version` (the crate version and the commit `just install` built from, `0.0.0 (43a58cd)`, `dev` without one) is only the client's warning. A client (`pb-client`) also refuses a daemon of another major or a lower minor than its own, whether the daemon answered or refused the handshake, naming both versions and `patchbay daemon restart`. A client limits only this handshake (10 s), connects once more past it, then fails naming the socket, so a connection a stopping daemon stranded never hangs it; later calls wait as long as they need. Method names are domain verbs.

| Method | Purpose |
| --- | --- |
| `repo.open {path}` | Register a repo; returns package manager and default branch |
| `workflow.list {repo}` | The repo's workflows, `WorkflowList {workflows: [{id, name?, source: {text, path}, warnings?, error?}]}`, by id: each `*.toml` right in `.patchbay/workflows/` of the repo's top level, read by the daemon (D48). `source` is what `patch.start` takes as its `workflow`. A file that doesn't read, parse or validate is listed with its `error` and no `name`; skills are checked by `patch.start`, not here. No folder lists none. Refused with `INVALID_PARAMS` for a repo path that isn't absolute, isn't there or isn't in git. A read (D47). |
| `workflow.get / save / validate` | `save` writes TOML and returns the new fingerprint |
| `inbox.list / route / snooze / draft_details` | Plan inbox (M1+) |
| `patch.start {repo, workflow?: {text, path}, brief, name?, branch?, reuse_branch?, autonomy?}` | Creates the workdir (on an existing `branch` with `reuse_branch`, D24), starts the first phase, returns `PatchId`. Without a workflow the phase is a session on Claude Code with the user's default model (D38). `repo` is the repo's path on the daemon's disk for now; the daemon names the patch from its brief and applies its default autonomy when they're left out. The workflow travels as text and path, so a remote daemon never reads the client's disk (D48). `workdir?` and `account?` come later. |
| `patch.list`, `patch.get {patch}` | Snapshots: a `PatchSummary` per patch (with `stuck: {error}` while the daemon can't carry it on, or while its Conductor, open for longer than it gets to take a message, hasn't reached its session, as on a login or trust screen: no `claude` hook runs before those), or one patch's `PatchView` with its steps, runs and asks. A `PatchSummary` also carries `remote_url?`, the repo's `origin` URL without credentials, kept in memory and looked up off the patch's actor; without `origin` the field is absent |
| `patch.handoff {patch, run}` | A run's handoff text, `Handoff {text}`, read by the daemon from the workdir or the copy kept after a delete (D24, D48); refused with `INVALID_PARAMS` for an unknown patch or run, a run with no valid handoff, or a handoff file that is gone or isn't a plain file in plain folders |
| `patch.diff {patch, run?, base?}` | A run's diff of the current phase, `DiffView {recorded, files, unified, cut}`: its restore point to where it last ended, else to the next run's, else to the workdir for the newest; ending where it ended keeps a run's diff after a Rerun from start, which begins at the same point. With no `run`, the phase's first restore point to the workdir. The read waits its turn with the patch's own restore points, so neither fails on git's index lock. `unified` is cut at 1 MiB (`cut`), `files` stays complete. A run with no restore point (a shell step in a `dir` workdir) answers `recorded: false`. `base: true` is the patch's **final diff**: the commit its branch was at when the patch opened to the workdir, uncommitted and untracked files included (on a branch taken over with `reuse_branch`, the commits already there are left out), `recorded: false` without a base (a `dir` workdir). Refused with `INVALID_PARAMS` for `base` with `run`, an unknown patch, a run not in the current phase, or a workdir that is gone. A read (D47). |
| `patch.continue {patch, text}` / `follow_up {patch, workflow?: {text, path}, text}` | The next message of a finished phase, with no ask (D36, D38): Continue sends `text` to the step's last session (`claude -p --resume`, never `--fork-session`); Follow up starts the next phase from the patch's newest handoff, in the workflow sent, else a fresh session. A session run's handoff is its last reply, which the daemon writes. Both return the patch's summary, and are refused with `INVALID_PARAMS` unless the patch is finished. |
| `patch.rename {patch, title}` | Gives the patch its title (D53): trimmed, one line, 1 to 80 characters. Records `PatchTitled{title, by}` and returns the patch's summary, whether or not a run is live. A Conductor can't rename over a person's title. Refused with `INVALID_PARAMS` for a closed or unknown patch or a title that doesn't fit. |
| `patch.pause {patch}` / `resume {patch}` | Anyone may pause; resume restores the wants. Both return the patch's summary. |
| `patch.interrupt {patch, run?} / close {resolution, cleanup, confirm?} / reopen {patch} / forget {patch}` | Patch lifecycle (D37, D39). Close with `delete` on a patch closed with `keep` deletes its workdir. Forget removes a closed patch whose workdir is gone. Interrupt sends the harness's own interrupt to one live run, or to every one: Esc into an interactive run's terminal, SIGINT to a headless run, whose process it ends (the run exits with its usual `next` ask). `Interrupted` is recorded once it is sent, then the client hears. Refused with `run_not_live` (the run named isn't live, or none is), or `invalid_params` for a shell run, which has no turn. For a session run that waits for the Conductor's earlier turn, that turn is interrupted, and nothing is recorded. Close answers the patch's open `next` ask with Close, so every client has one close; with none open, core closes it directly: live and exited runs end with no outcome, the phase ends and the other open asks close with the patch. |
| `step.open {patch, run}` | Terminals, files, handoff and devices for the step view |
| `terminal.attach` | Not a call: a client `subscribe`s to `terminal:<id>` from `since: 0`, replays the recording through its own emulator and lands on the current screen, then follows live frames. |
| `terminal.input {terminal, bytes}`, `terminal.resize {terminal, rows, columns}` | Type into (`bytes` base64) and resize a live interactive run's terminal or a live patch terminal (D54); a terminal has one size, the last resize wins. Refused with `terminal_ended`, `unknown_terminal`, or `headless_terminal` (a headless run's). Typing that answers an open ask (D38) comes with the question asks. |
| `terminal.open {patch, kind: shell}` | Opens a shell tab (D54): the daemon spawns `$SHELL` in the patch's workdir, records `TerminalOpened`, and returns `{terminal}`; the client attaches by subscribing to `terminal:<id>`. Refused with `INVALID_PARAMS` for an unknown or closed patch, a workdir not made yet, or `kind: conductor` (the daemon opens the Conductor itself). |
| `terminal.close {terminal}` | Closes a shell tab: kills its terminal and records `TerminalClosed`. Refused with `unknown_terminal`, `terminal_ended`, or `INVALID_PARAMS` for a run's terminal or the Conductor's. |
| `conductor.open` / `conductor.close` | Opens the main Conductor (D56) and returns `{terminal}`, or returns the open one's; close ends its session, open or not, and changes nothing when there is none. Its terminal takes `terminal.input`, `terminal.resize` and attach by subscribe like a patch terminal; `terminal.close` refuses it with `INVALID_PARAMS`. |
| `ask.list`, `ask.answer {ask, choice?, text?, action?, review?, confirm?}` | The ask queue. Close with delete on unfinished work is refused with `unfinished_work` (what would be lost); the client resends with `confirm: true`. An answered ask gives `ask_closed`. A question carries the agent's choices; a `next` ask takes one of its five actions (D38). |
| `review.diff {patch, run, scope}` | The diff the review page shows, from restore points: one run, or the phase so far (D46) |
| `run.hook {harness, event, payload}`, `run.report {outcome}`, `run.ask`, `run.spawn {spec}`, `run.send {to, body}` | Worker methods, for the caller's own run only (D36, D44, D47) |
| `history.query {range, filters}` | Timeline rows |
| `limits.get` | Account windows, reported or estimated, with their age |
| `settings.get / set` | Settings |

- **Scopes (D47):** `initialize` with a run token makes a worker, limited to `run.*` for that run. With a read-only token it's an observer: `patch.*` and `ask.list` reads, `history.query` and subscriptions, nothing that answers or changes a patch, for sharing a patch's feed or a dashboard. Otherwise it's an operator, with the user's session. A worker can never answer its own asks.
- **MCP (v0.1):** `patchbay mcp` serves the operator's reads as MCP tools on stdio: `patches {all?}`, `patch {patch}`, `asks`, `handoff {patch, run}`, read over RPC as client `patchbay-mcp`. A tool answers the daemon's JSON as `structuredContent` and as text, beside a short text summary. Inputs name a patch by name or id prefix, as the CLI does, so their schemas come from `pb-cli`'s input types, not from `schema/`. It also serves `diff {patch, run?}`, `recording {patch, run}` (the end of the run's terminal as plain text, 16 KB), `interrupt {patch, run?}`, `follow_up {patch, workflow?, text}` and the actions of #303; an agent in a run is refused the actions.
- **The Conductor (D53):** its terminal holds a token and `PATCHBAY_CONDUCTOR=<patch id>`, and it is launched with `patchbay mcp` as an MCP server whose tools need no permission answer. `initialize` with that token makes the connection that patch's Conductor: it reads any patch, and answers asks (never with Close), continues, follows up, interrupts and renames only its own, recorded `by = conductor, via = mcp`; another patch is `other_patch`. It also starts patches with `patch.start`, each recorded with its patch as the **parent**: MCP's `start` with no `repo` means the parent's repo, and the daemon takes any checkout of that repo, the parent's worktree included, as the parent's repo, so the new patch never starts from the parent's branch. A patch that has a parent, is closed or is no longer listed can't start one. Anything else is `INVALID_PARAMS`. It never answers an ask about a run of a session phase, whose runs are its own turns. A tool's `patch` is then optional and means its own, and `title {title}` renames it. With `PATCHBAY_CONDUCTOR` set, the CLI refuses every command that acts, so none is recorded as the person's. A follow-up asked while a session run is live is refused like anyone's, so on a session patch the Conductor cannot start a phase from its own turn (see #431).
- **Subscriptions:** `subscribe {topics, since?}`; M0 topics are `patches`, `asks`, `patch:<id>` and `terminal:<id>` (`limits` later). `asks` carries every open ask, as `ask.list` answers, so a client needs no refetch. Each topic sends its snapshot first, then `event` notifications carrying snapshots (`PatchSummary` list, `AskView` list, `PatchView`), never stored events (D25). `terminal:<id>` pushes `{seq, t, bytes_b64}` chunks; `seq` counts per terminal and `since` replays from the recording. The snapshot topics (`patches`, `asks`, `patch:<id>`) are latest-wins: the daemon pushes a topic only when its snapshot differs from the last one pushed, never waits for a reader, and a slow client finds only the newest snapshot pending, never a backlog. Subscribing again to a topic replaces that connection's stream and sends a fresh snapshot. A terminal subscriber whose buffer fills gets a `resubscribe` error naming the topic and is dropped; it subscribes again and gets a fresh snapshot. `unsubscribe {topics}` stops those topics for this connection, and the client drops what it had queued for them; a topic not subscribed is a no-op, and subscribing again starts with a fresh snapshot or, for a terminal, a replay from the start.
- **Errors:** JSON-RPC's `-32700`, `-32600`, `-32601`, `-32602`, `-32603`, plus `ask_closed` −32001, `unfinished_work` −32002 (data: changed, commits, tip, locked), `resubscribe` −32003, `version_mismatch` −32004, `unknown_run` −32005 (a run token the daemon never issued, or a worker call with none: the hook exits 1 and the stop goes through), `other_patch` −32010 (data: patch; a Conductor acted on a patch that isn't its own). `data` is tagged by `name`.
- **Reconnect:** the client sends its `since_seq` cursor; the server replays from the log, or from the recording for terminals.
- **Versioning:** `protocol_version` is semver, now 0.14.0; compatible when the first non-zero component and all before it match, as cargo reads versions (below 1.0 the minor breaks). Only additive changes within that. Below 1.0, adding a variant to an enum a view or answer carries (`PatchStatus`, `RunState`, `AskKind`, `StepKind`, `Outcome`, …) bumps the breaking component (0.1 → 0.2), so `initialize` refuses an older client with both versions named instead of a frame failing to parse; unknown-variant fallbacks are reconsidered at 1.0. Public enums are `#[non_exhaustive]`. `docs/protocol.md` and `schema/*.json` are generated in CI and snapshot-tested with `insta`.

## Engine

The engine is pure, in `pb-core` (D11). It never performs I/O and never reads a clock: `decide` records events, `evolve` folds them, and `wants` says what must be true now. The daemon makes each want true and feeds the results back as commands.

```rust
pub trait Decider {
    type State; type Command; type Event; type Want; type Error;
    fn decide(state: &Self::State, cmd: &Self::Command) -> Result<Vec<Self::Event>, Self::Error>;
    fn evolve(state: Self::State, event: &Self::Event) -> Self::State;
    fn wants(state: &Self::State) -> Vec<Self::Want>;
    fn initial() -> Self::State;
}
```

- **Aggregates:** `Patch` (all routing, across its phases) and `Account` (an account's limit windows and readings). Settings are a config file (§ Code style and testing), not an aggregate.
- **The loop:** fold the log, compute the wants, make each one true unless it already is (run `key`'s current terminal either exists or gets started; a pending run wants a new one, and a terminal it had before is ended), record what happened as events. Startup, a daemon restart and a laptop waking all run this same loop.
- **Stored:** events (inputs and decisions), never effects. Routing decisions (`EdgeTaken`) are stored so a log replays the same way under a newer engine.
- **Runs (D37):** pending → live ⇄ exited → done{outcome, handoff}. Done is final. Working and waiting inside live are what the harness reports now; they decide nothing, so they aren't stored. An interrupt keeps the run live. A terminal that ends while its run isn't done makes the run exited. Run keys are paths (`p1/impl#2`, `p1/research#1/reader.2#1`), so runs form a tree (D44).
- **Asks (D38):** four kinds. `permission` and `question` come from the harness and their answers go back to it. A `permission` ask is about a live run, at most one per run, with choices `allow`, `always` and `deny`; only `deny` takes text, the agent's reason. `always` ("allow for this session") runs the tool and adds a session rule, shown in the ask's text (`Bash: cargo test -p pb-core  ·  always: Bash(cargo test:*)`); the rule is rebuilt from the request, never stored beyond the text. It is not a decision point: it ends no phase, spends no run cap and opens no `next` ask, and the run's end (exit, done, or a pause, which kills the run) closes it with no event, as do comments sent to the agent (a review's Changes, D46), which leave no hook waiting. A stop block or a review ends no run, so the ask stays open and answerable: a background subagent may still wait on it. A headless run's hook waits on the queue (up to 24 h, D15) and the run keeps streaming; if the hook goes away first (Claude Code's own timeout, the hook process killed), the ask closes as `Answered{choice: deny, by: patchbay, via: harness}`, which is what Claude Code does then, and a later answer is refused as closed. A hook that dies with its run's end (a pause, stop or close kills claude's process group, hook included) is no deny: the run's end closes the ask with no event. While a run is live the daemon takes only the answer to its open `permission`, `question` or `review` ask; an answer to any other ask is refused at once; `review` comes from a reviewed step (D46); `next` is Patchbay's own, with a `why` of `ended(outcome)` (any end but `success`), `cap`, `exited`, `limit`, `no report`, `failed(effect)` or `reopened`. A `failed(restore)` or `failed(run)` ask is about its pending run, which never started: Continue retries the restore (or the run) and the run starts, the text after its note; Rerun spawns a new run, from the same restore target with `from_start` (for `failed(run)`, the run's own target, else where the step's latest started run began), and the pending run is done with no outcome, as it is for Go to step, Follow up and Close. No edge is taken and no run cap is spent. A `failed(workdir)` ask is about no run: Continue, Rerun, Go to step and Follow up on it retry the workdir, and the first run starts once it is ready: Go to step's step, else the phase's start step, with the latest answer's text as its first message, whichever action it is; a Continue's or Rerun's text comes after the Follow up's text when one started the phase (D42). Every action is legal on every `next` ask: Continue{text?}, Rerun{note?, from_start?} and Go to step{step} stay in the phase; Follow up{workflow, input} and Close{resolution, cleanup} leave it. A `next` ask is about a run, and a `cap` ask about the capped step's latest run, so Continue and Rerun give that step one more go. A person who types into a run's terminal answers its open ask (`via: terminal`).
- **Who answers (D35):** a person, or a client that answers automatically. Only a person goes past a run cap or a phase cap (D22).
- **Closed patches (D39):** a closed patch takes only `Reopen` and `WorkdirRemoved`; a late exit from a terminal one of its runs had before changes nothing. Its status is `closed`. A reopened patch carries on in its last phase, which `PatchReopened{phase}` names; its next Close or Follow up writes `PhaseEnded` for that phase again, so a phase can end more than once. After 3 Reopens whose `by` isn't a person, only a person reopens (`ReopenCapNeedsPerson`); a person's Reopen is never limited and doesn't count.
- **Drivers (D44):** `session` (one agent conversation, no graph), `workflow` (a TOML graph) or `script` (M2). All use the same primitives: spawn, await, send, ask, wait.
- **Paused patches (D43):** `Pause{by}` and `Resume{by}` (`patch.pause`, `patch.resume`) record `PatchPaused` and `PatchResumed`. A paused patch wants only its open asks, so no workdir, run, restore or cleanup happens; Resume brings back the wants it had. Its status is `paused`, ahead of `needs-you`. A person's answer is recorded, and what it starts waits for Resume; an answer by anyone else is refused (`Paused`), except a Close by the main Conductor (D56). Facts the daemon reports are still recorded. Pausing a paused patch, resuming an unpaused one, and either on a closed one change nothing; a Close ends the pause. Killing a live run's process is the daemon's job (#225).
- **Properties (D43):** automatic work is bounded, and `wants` is never empty for an open patch that isn't paused.
- Time and IDs come in through commands. Every stored event carries `type` and `v`; old versions are upcast on read in `pb-store` (D25).

**Events** (append-only):

| Group | Events |
| --- | --- |
| Patch | `PatchOpened{brief, workdir{kind, repo, path}, branch?, autonomy, by, parent?}` (`kind` is `worktree`, or `reused-branch` when the branch was there before the patch; a stored one without `by` reads as a person's), `WorkdirReady{path, branch, base?}` (the first run starts on it), `PatchTitled{title, by}` (`by` the Conductor or a person; a person's title is never overwritten, D53), `PatchClosed{resolution, cleanup, by, reason}`, `PatchReopened{phase, by}`, `PatchPaused{by}`, `PatchResumed{by}`, `WorkdirRemoved` |
| Phases | `PhaseStarted{phase, driver, workflow?, fingerprint?, origin, input?}` (`driver` is `workflow` or `session{harness, model?, effort?}`; `workflow` in full and its `fingerprint` only for a workflow; a session phase runs as one `session` step, `p1/session#1`, `#2`…, with no handoff file, its handoff the run's last reply, and a cap that only automatic Continues (and Patchbay's Rerun or Go to step) spend; `origin` the brief or `handoff{run}`; `input` a Follow up's text), `PhaseEnded{phase, answer?}` (`answer` the ask whose Follow up or Close ended it; none for a Close with no ask) |
| Runs | `RunSpawned{key, parent?, spec, by, seq, note?, session?}` (`by` the graph or an answer; `session` when it resumes an earlier run's), `TerminalStarted{key, terminal, restore_point}`, `SessionBound{key | terminal, session, harness, version, cwd}`, `Interrupted{key, by}`, `RunExited{key, exit?, restore_point}` (`exit` the terminal's exit code, above 128 a signal), `RunContinued{key, text?, by}` (no `text` when typed into its live terminal), `RunDone{key, outcome?, handoff?, restore_point}` (`handoff` only when valid, so no next step takes an incomplete one), `ReviewRequested{key, outcome, handoff?, restore_point, scope}` (a reviewed run passed its stop; Approve's `RunDone` takes these) |
| Patch terminals | `TerminalOpened{terminal, kind, session?}` (`kind` is `conductor` or `shell`; `session` the Conductor's), `TerminalClosed{terminal}`; the Conductor's `SessionBound` names its terminal instead of a run (D54) |
| Main Conductor (the daemon's log, `daemon.jsonl`, not a patch's; D56) | `TerminalOpened{terminal, kind, session, at}` (`kind` is `conductor`), `SessionBound{terminal, session, harness, version, cwd, at}` (once a turn's hook names a session it wasn't on), `TerminalClosed{terminal, at}` (the next open resumes the session), `ConductorClosed{at}` (`conductor.close`: the next open starts a fresh one) |
| Handoffs | `OutcomeReported{key, outcome}` (latest wins), `StopBlocked{key, reason}` (the handoff gate refused a stop), `HandoffWritten{key, path, sha}` (any file at a stop, valid or not, so the log keeps a copy) |
| Routing | `EdgeTaken{from, edge, outcome}`: the graph followed a real edge. Go to step is recorded by its `Answered` and the `RunSpawned{by: answer}` that follows |
| Asks | `AskOpened{ask, kind, run, text, choices?, why?}`, `Answered{ask, choice?, text?, action?, review?, by, via}` (a Follow up's `action` names its workflow by id; `PhaseStarted` holds it in full; `review` is Approve or Changes{fresh} on a `review` ask) |
| Messages | `MessageSent{from, to, body}` |
| Services | `ServiceReady{name, port}`, `ServiceStopped{name}` |
| Effects | `EffectFailed{want, error}` (`want` is `workdir` or `restore`) |
| Agent activity | `PermissionDecided{rule?}` |
| Fan-out | `TakePicked`, `PartsMerged`, `MergeConflict` |
| Limits | `LimitReading{account, window, used, resets_at, source, as_of}`, `LimitReached` |

**Wants** (computed, never stored): `Workdir` (until `WorkdirReady`; held back while its `failed(workdir)` ask, or a `reopened` ask before it was made, is open), `Run{key, continuation?, message?}`, `Restore{key, to}` (Rerun from start, until the run's first terminal; held back, with its `Run`, while its `failed(restore)` ask is open; a `failed(run)` ask holds back the `Run` the same way), `Service{name}`, `Ask{ask}`, `Deliver{to, msg}`, `WakeAt{t}` (continue after a reset), `Cleanup` (a patch closed with `delete`: its workdir's removal, until `WorkdirRemoved`). A paused patch wants only its `Ask`s.

**Commands:** `Open`, `WorkdirReady`, `TerminalStarted`, `SessionStarted{key, session, harness, version, cwd}`, `TurnEnded{terminal, handoff?, can_block}` (the handoff gate: `handoff` is the file and its text, `can_block` false when the harness can't refuse a stop or the run is headless, so the gate checks once), `TurnStarted` (closes an ask answered in the terminal), `Report{outcome}` (rejected with the step's legal outcomes when it has none such, nothing stored), `PermissionRequested{key, terminal, text, ask}` (the adapter renders `text` from the tool and its input), `QuestionAsked{key, terminal, text, choices, ask}` (one question of the harness's, as a `question` ask; a run has one `permission` or `question` ask open at a time, and a left terminal changes nothing), `HarnessAskReleased{key, terminal}` (the hook holding that ask went away: Patchbay answers a `permission` ask `deny` and a `question` ask with nothing), `Interrupted{by}`, `TerminalExited{outcome?, handoff?}` (`handoff` the one Patchbay wrote), `Answer{ask, choice?, text?, action?, review?, next, by, via}` (the only way to continue a run; no `Continue` command; `review` answers a `review` ask, Changes with text; `next` is the `next` ask a reviewed run that ends may route into), `Spawn{spec}`, `Send{to, body}`, `Tick{now}`, `EffectFailed{want, error, ask}` (opens a `next` ask, why `failed(want)`), `Reopen{by, ask}` (`patch.reopen`; opens a `next` ask, why `reopened`; only a person's after 3 automatic ones), `Pause{by}` and `Resume{by}` (a pause; resume restores the wants), `WorkdirRemoved` (the daemon removed the workdir of a patch closed with `delete`, at the Close or later on a `keep` one). Each carries `now` and any new IDs. Interrupt itself goes from the client to the harness adapter, not through the decider; the daemon records it afterwards.

## Workflows

A workflow is a TOML file in `.patchbay/workflows/`. Edges route on the outcome of the step they leave (D22), and the workflow's fingerprint is the hash of everything except `[layout]` (D10). A workflow's id is its file stem (`feature.toml` → `feature`); `name` is a display label. A phase can instead be driven by a script (M2, D44); its language is settled by a spike.

| Step kind | Outcomes (`on`) | Default |
| --- | --- | --- |
| `agent`, `shell` | `success`, `fail` | `success` |
| `route` | its own custom outcomes | none; every edge names one |
| `fanout` | `success`, `fail` | `success` |

A reviewed step (D46) can also end with `changes`.

- `mode` (agent and route steps only; `interactive` by default, `headless` opts out, D14) is how the step's runs talk to their harness: `claude -p`, or a session in a terminal. On any other kind it is an unknown field, refused when the workflow loads. A run follows its step's current `mode`, so a Continue after a change launches in the new mode (`--resume` works for both).
- `max_runs` (default 3 for every step, set per workflow or per step) is how many runs a step may have in one phase (D22). Entering it once more opens a `next` ask (`cap`); only a person goes past it.
- `max_phases` (default 1) is how many phases of this workflow a patch may have, counting its first; past it only a person follows up into the workflow (D22). Set, it enters the fingerprint; absent, it doesn't.
- An agent or route step names a `skill` written `<source>:<name>`, `project:` for the repo's or `library:` for the person's skill library (D51), a `prompt` (text only; long or reusable prompts are skills), both, or neither (D49). The session's first message is the skill's call (`/patchbay-worker:<name>` in Claude Code, D51), that call followed by `<prompt>` (the prompt is the skill's arguments, `$ARGUMENTS`) or the prompt, with the previous handoff and the note; with neither, it is only the handoff and note (nothing for a start step), and the person types into the terminal. A bare name or an unknown source fails to load at the step's `skill`. The name follows the Agent Skills rule: 1–64 lowercase letters, digits and single `-` inside. Whether the skill exists (its folder has a `SKILL.md`) is checked at start and at a Follow up, and again when the run spawns; `project:` links the workdir's copy, else the checkout's.
- An outcome name is a lowercase name: letters, digits, `-` and `_`, not starting with `-` or `_`, at most 63 characters (`[a-z0-9][a-z0-9_-]*`). A workflow with another spelling (`Needs Work`) is refused at load, at `edge[N].on`, and stored events and report files are read the same way; nothing folds case.
- A route step's agent gets the step's custom outcomes in its prompt and reports one (D36). An outcome outside them makes the handoff invalid.
- `permissions = { allow = [...], ask = [...], deny = [...] }` on an agent or route step, each list optional, in the harness's own rule syntax (`"Bash(pnpm *)"`), compiled into the per-run settings on top of the user's own settings, where deny wins (D15). Autonomy is a patch setting, not this (D38).
- `session = "fresh" | "continue"` on an edge (default `fresh`): `continue` spawns the next run on the same harness session as that step's latest run, so `tc` failing back into `impl` keeps what `impl` just tried (D37). A `continue` edge taken before its step has run starts fresh.
- An **end** is any outcome with no edge (D36): the phase ends there with that outcome: a `success` end finishes it with nothing in the queue, any other opens a `next` ask. A step with no edges out is an end on every outcome.
- `review = { by = "human" | "judge", rounds = 3, scope = "run" | "phase" }` on any step (D46). Changes continues the same run with the comments, `rounds` times when set (then the run ends with `changes`), until approved when not; an `on = "changes"` edge leaves the step instead, and a shell step ends with `changes`.
- A workflow has no `[workdir]`: a repo's environment is an ordinary step (D42). `[[service]]` (later) starts before the start step and stops when the phase ends; `outputs` on a step names the files it produces.
- `can = ["spawn"]` or `["spawn", "message"]` on an agent step, with `limits = { children, depth, concurrent }` (D44, M2 and later).
- `[conductor]` (optional) configures the patch's Conductor (D53): `harness`, `model`, `effort`, `milestones` (which notes it gets, of `step-started`, `step-finished`, `ask-opened` and `phase-ended`) and a `skill` (`<source>:<name>`, D51) or `prompt`. The skill or prompt goes into its first message, so it can say what to do on a milestone. Without the table, the Conductor is Claude Code with the person's default model and gets every milestone. Unknown keys and milestones are refused when the workflow loads.
- The repo config `.patchbay/config.toml` names the `ship` workflow a `next` ask offers as a Follow up (D39); a Follow up with only a prompt starts a fresh session (D38). `patchbay init` writes a default `ship`. Unknown keys are errors.
- Validation is pure (`Workflow::validate(self) -> Result<ValidWorkflow, Vec<Diagnostic>>`) and returns the same diagnostics the editor shows. Err comes only with an error and holds every diagnostic; `ValidWorkflow` carries the warnings and infos and the edge each step takes on each outcome. Each `DiagnosticId`:
  - Errors on the shape, which stop the other rules: `MissingStart` (start names no step) · `DuplicateStep` · `UnknownStep` (an edge into or out of nothing) · `OutcomeNotForKind` (an `on` the step can never end with, per the table above) · `ContinueNeedsSession` (`session = "continue"` on an edge into a shell or fan-out step, which has no single session; reported on that step).
  - Errors on the graph: `Unreachable` (no path from start) · `RouteNeedsTwoOuts` · `RouteEdgeWithoutOutcome` (every edge leaving a route step names a custom outcome) · `JoinNotForMode` (a takes fan-out joins with `pick`, a parts fan-out with `merge`) · `NoEnd` (no reachable step without an edge out, so every path loops and can only stop at a cap).
  - Info `UnroutedOutcome`: a reachable step that has edges out can end with an outcome that has none, so the phase ends there on it (D36). The editor shows it on the step.
  - Warning `ShipWithoutReview`: a shell step running `gh pr create`, `gh pr merge` or `git push` is reachable from start without passing a reviewed step.
  - Warning `ContinueBeforeRun`: a reachable `continue` edge `S → T` (not a self-loop) where start reaches `S` without passing `T`, so the edge can be taken before `T` has run (`plan → impl`); reported on `T`.

```toml
# .patchbay/workflows/feature.toml
name = "Feature"
start = "plan"
max_runs = 3

[[step]]
id = "plan"
kind = "agent"
label = "Plan"
harness = "claude-code"
model = "opus"
effort = "high"
skill = "project:plan"                    # .claude/skills/plan/SKILL.md
handoff.required = ["What I did", "Decisions and why", "Known gaps", "For the next step"]

[[step]]
id = "impl"
kind = "agent"
label = "Implement"
harness = "claude-code"
model = "sonnet"
effort = "high"
skill = "project:build"
max_runs = 4
permissions = { allow = ["Edit", "Bash(pnpm *)"], deny = ["Bash(git push *)"] }

[[step]]
id = "tc"
kind = "shell"
label = "Typecheck"
command = "pnpm tsc --noEmit"
review = { by = "human", scope = "phase" }   # a person approves the phase's diff once it typechecks

[[edge]]
from = "plan"
to = "impl"

[[edge]]
from = "impl"
to = "tc"

[[edge]]
from = "tc"
to = "impl"
on = "fail"
session = "continue"   # back into impl's latest session, with the typecheck output

[layout]            # editor only; not part of the fingerprint
plan = [30, 190]
impl = [220, 190]
tc = [410, 190]
```

`tc` has no edge on `success`, so the phase finishes there; from the finished patch, Follow up offers the repo's `ship` workflow, for example:

```toml
# .patchbay/workflows/pr.toml
name = "Open PR"
start = "commit"

[[step]]
id = "commit"
kind = "agent"
model = "haiku"
prompt = "Commit the work with a message drawn from the handoffs."

[[step]]
id = "pr"
kind = "shell"
command = "git push -u origin HEAD && (gh pr create --fill || gh pr edit --body-file .patchbay/pr-body.md)"

[[edge]]
from = "commit"
to = "pr"
```

**Fan-out (M2, D41).** A `fanout` step holds its lanes and its join. Each lane runs in its own workdir, branched from the patch's at the fan-out.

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
join = { pick = "human" }   # or { pick = "judge", judge = { harness = "claude-code", model = "opus" }, criteria = "…" }
                            # parts mode: { merge = "git" | "handoffs", on_conflict = "ask" | "agent" }
```

**Services (D42, later).**

```toml
[[service]]
name = "web"
command = "pnpm dev"
ready = { http = "http://localhost:3000/health" }
```

## Runs and handoffs

Every run that's done with an outcome leaves a handoff, so the next step always has one. Agents write their own; Patchbay writes them for shell and fan-out steps.

| Step kind | Done when | Outcome | Handoff written by |
| --- | --- | --- | --- |
| agent / Claude Code | `Stop` fires and a valid handoff exists; for a route step, an outcome was also reported. An interactive run also waits for that stop's turn to be over, as the repo's own `Stop` hooks can send the agent on. Otherwise the hook blocks with "Write your handoff to $PATCHBAY\_HANDOFF with sections: …" (and, on a route step, "report one of: …"), at most 2 times per run across its terminals (D23); then a `next` ask opens (`no report`). | `success` unless the agent reports `fail`; a route step's reported outcome (D36) | The agent |
| agent / Codex (M1) | The turn completes. A missing handoff, or a route step's missing outcome, gets up to 2 follow-up turns. | same | The agent |
| agent / ACP (M2) | `session/prompt` returns; same follow-up rule | same | The agent |
| shell | Process exits | exit 0 = `success`, else `fail` | Patchbay: command, exit code, last 200 lines of output |
| fanout | Every lane is done and the join decides | `success` / `fail` | Patchbay: one section per lane, then what was picked or merged |
| any reviewed step (D46) | As above, and then approved | Its own on Approve; Changes continues the run, or ends it with `changes` (a `changes` edge, a shell step, used-up `rounds`) | As above, plus the review comments |

- **Path:** `$PATCHBAY_HANDOFF` = `<workdir>/.patchbay/handoffs/<seq>-<step>-r<n>.md`, with lanes as `<seq>-<step>.l<lane>-r<n>.md`. `seq` is the two-digit order of `RunSpawned` in the patch, across its phases (`03-impl-r2.md`). The folder is git-excluded (D24), and every handoff is copied into the log.
- Patchbay writes the frontmatter, including the outcome; the agent writes the sections. Valid = the file exists, every required section (a `##` heading, outside the frontmatter and code fences) exists and isn't only whitespace, and a route step reported one of its outcomes: the `on` values of the edges leaving it. Every file found at a stop goes into the log (`HandoffWritten`), valid or not.
- After the last block, or the one check of a harness that can't block, the run is done with no outcome and no handoff, and the `no report` ask names what was still missing and where the incomplete handoff is. Continue resumes the run's session; Rerun starts fresh from the previous step's handoff.
- A fresh session's first message is the step's skill or prompt, with the previous handoff and the note. An edge with `session = "continue"` spawns the next run on the previous run's session instead, with the new handoff as its message; a run's own terminals always share its session (D37).

```markdown
---
patch: rate-limit
step: impl
run: 2
outcome: success          # success unless the agent reported fail
from: { harness: claude-code, model: sonnet-4.6 }
started: 2026-10-05T14:10:00Z
finished: 2026-10-05T15:20:00Z
diff: { files: 3, add: 110, del: 6 }
checks: { typecheck: fail(3) }
---
## What I did
## Decisions and why
## Known gaps
## For the next step
```

## Claude Code adapter

Patchbay drives Claude Code with per-run settings and its plugin; `~/.claude` is never edited (D20). Claude Code keeps what it does best (D49): its session, interrupt, `/rewind`, limit waits and permission rules. Every contract here is checked against the pinned Claude Code version, **2.1.296**, in the e2e tier; its recorded payloads are the fixtures in `crates/pb-harness/tests/fixtures/claude-code/2.1.296/`.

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

**Launch:** `claude --settings <run_dir>/settings.json --plugin-dir <patchbay-worker plugin> --session-id <uuid> --permission-mode <step mode> [--model …] "<first message>"`. `--permission-mode` is always passed: without it the user's own `permissions.defaultMode` applies, and a user default of `auto` never asks. The first message is `/<skill> …` or the step prompt, with the previous handoff and the note. **Continue** (D37): `claude --resume <session> --settings …` from the run's own workdir, never another (Claude Code itself resumes from any folder; this is Patchbay's rule). On a done run it is the same `claude --resume <session> --settings …`: the new run continues the session. A fork (`--fork-session --session-id <new uuid>`, which starts with `SessionStart{source: "fork"}` and leaves the old transcript untouched) is for two runs holding one session at once (fan-out, M2). Env: `PATCHBAY_SOCKET`, `PATCHBAY_PATCH`, `PATCHBAY_STEP`, `PATCHBAY_RUN`, `PATCHBAY_TOKEN` (the worker scope, D47), `PATCHBAY_HANDOFF`. The plugin carries Patchbay's hooks, its MCP server in worker scope (`report`, `handoffs`; `spawn` and `message` when the step has them) and its skills; the settings carry the step's `permissions` and allow `Workflow(<name>)` when a step runs a Claude Code workflow (M1). **Interactive launch (#382):** the headless launch without `-p`, `--output-format`, `--verbose` and `--permission-prompts`: `claude --session-id <uuid> [--model …] [--effort …] --permission-mode <mode> --settings <file> [--plugin-dir …] [-- <first message>]`, with no positional when there is no first message; Continue is `claude --resume <session> [--fork-session --session-id <new uuid>] <same flags> [-- <message>]`, with `Carry on where you left off.` when there is no message (a session resumed with no prompt sits idle). A resumed run whose transcript shows no turn and whose hooks stay silent for 30 s from its terminal's start, and whose terminal looks idle, has its terminal ended and is exited, with the `exited` ask, which says why (#497). The last terminal title decides: one that starts with `✳` is idle, with `◐` or `◑` at work. With no title (a dialog sets none) or any other, it is idle when it drew at most 250 bytes in the last 10 s. One that doesn't look idle is looked at again every 10 s. Once a person has typed into the terminal it is never judged again, so their draft isn't lost; what an attached terminal sends on its own (focus reports, answers to queries) and arrow keys, all input that starts with ESC and isn't a paste, don't count as typing. The terminal counts because the person's own `SessionStart` hooks and `/compact` hold the first line back for as long as they take, while Claude Code shows that it works (on 2.1.358 it draws about 3000 bytes in 10 s behind a hook, 530 with `prefersReducedMotion`, 63 at an idle prompt); the title comes first because an idle prompt whose status line redraws each second draws 417 to 584. A fork, whose new session has no transcript yet, and a session whose transcript isn't where Patchbay looks are never judged. Same env. The settings of an interactive run add `SessionEnd` and the `statusLine`; a headless run's stay as they are. Its turns and tokens are summed from the session transcript (`transcript_usage`): one turn per assistant message id (as headless `num_turns` counts API calls), tokens once per message id, read from the transcript's length at the run's launch, since a Continue's transcript holds the earlier runs' lines. **Headless launch (#128):** an agent or route run without a terminal is `claude -p --session-id <uuid> --output-format stream-json --verbose [--model …] [--effort …] --permission-mode <mode> --permission-prompts none --settings <run_dir>/settings.json [--plugin-dir <run plugin>] -- <first message>`, the message last after `--` so one starting with `-` stays the prompt; started from the run's workdir with stdin `< /dev/null`. Autonomy maps by name: `manual`→`manual`, `auto`→`auto`, `bypass`→`bypassPermissions`. The settings file sits beside the run's plugin folder, is written fresh at each launch and carries the step's `allow`, `ask` and `deny` rules; `ask` rules reach the `PermissionRequest` hook (#204). The file carries the `Stop` and `PermissionRequest` hooks (`<dir of patchbayd>/patchbay hook <event>`, #218) while a daemon listens and `patchbay` is beside it; without them an `ask` rule and any prompt are denied by `--permission-prompts none`, and a permission request opens a `permission` ask and waits for its answer (#219). The user's own rules merge with these, and a user `deny` can beat a step's `allow`. Continue is `claude -p --resume <session> [--fork-session --session-id <new uuid>]` with the same flags and env as the launch, and `-- <message>`, from the run's workdir; with no message typed it sends "Carry on where you left off." (on a `no report` ask, the handoff-missing line of D23), since `claude -p --resume` without a prompt exits at once. A skill always runs through the per-run `patchbay-worker` plugin (`.claude-plugin/plugin.json`, `skills/<name>` linked to the skill's folder) as `/patchbay-worker:<name>`, so a same-named personal or project skill cannot shadow it. The first message is the skill call or prompt, the brief, the previous handoff, the note, a pointer to earlier runs' messages and handoffs in `.patchbay/handoffs/` (not on the patch's first run), the handoff rule and the report rule. A headless run also gets `CARGO_BUILD_JOBS` and `NEXTEST_TEST_THREADS` set to the machine's cores divided by the headless runs going, at least 2, so parallel patches don't each start a worker per core. `PATCHBAY_CLAUDE` replaces the `claude` program. The adapter reads the `stream-json` output: the `system`/`init` line gives the session, a `rate_limit_event` with status `rejected` gives the limit's `resetsAt`. Spike results: hooks fire under `-p` and block while the run waits; a hook's reply beats `--permission-prompts none`; namespaced plugin skills work under `-p`, linked or copied.

**Interrupt:** Esc into the run's PTY; the conversation survives. No hook fires on an interrupt and no `idle_prompt` follows it. The adapter learns of a person's Esc from the user line Claude Code appends to `transcript_path` (`[Request interrupted by user]`, or `[Request interrupted by user for tool use]` at a permission), or from SIGTERM to an open `PermissionRequest` hook. It reports such an interrupt before the terminal's exit, on exit and on restart recovery too, since the decider records an interrupt only on a live run. The transcript is read from its length at the run's launch (a restart reads the lines stamped since the terminal started); a line stamped within 5 s of a recorded `Interrupted` is that interrupt, so a `patch.interrupt` is recorded once, and a permission ask it closes carries that client's `via`. A permission hook that goes away in a terminal run waits up to 2 s for the tool-use line (a deny `via: terminal`) or the program's end (no event); with neither it closes as a deny by Patchbay. A headless run's permission ask closes with the `patch.interrupt` that ends it. `claude -p` exits 0 on SIGINT, with an `error_during_execution` result line (2.1.335); the run is exited, never done, and a restart that missed its exit leaves its ask to the person instead of carrying it on. An Esc before the turn's first output leaves no line (2.1.335), so nothing is recorded of it. A tool-use line stamped before an ask opened doesn't close it. When the session changes mid-run (`/clear`, `/resume`), the new transcript is read from its start, taking only lines stamped since the launch.

**Generated settings** — `<pb>` is the absolute path to the bundled `patchbay` binary (D7):

```json
{
  "hooks": {
    "PermissionRequest": [{ "hooks": [{ "type": "command", "command": "<pb> hook permission-request", "timeout": 86400 }] }],
    "PreToolUse":        [{ "matcher": "AskUserQuestion", "hooks": [{ "type": "command", "command": "<pb> hook question", "timeout": 86400 }] }],
    "Stop":              [{ "hooks": [{ "type": "command", "command": "<pb> hook stop" }] }],
    "StopFailure":       [{ "matcher": "rate_limit", "hooks": [{ "type": "command", "command": "<pb> hook stop-failure" }] }],
    "Notification":      [{ "matcher": "idle_prompt|permission_prompt|agent_needs_input|quota_auto_resume_fired|quota_auto_resume_stale|quota_auto_resume_disabled", "hooks": [{ "type": "command", "command": "<pb> hook notification" }] }],
    "UserPromptSubmit":  [{ "hooks": [{ "type": "command", "command": "<pb> hook user-prompt-submit" }] }],
    "PostToolUse":       [{ "hooks": [{ "type": "command", "command": "<pb> hook post-tool-use", "async": true }] }],
    "PostToolUseFailure": [{ "hooks": [{ "type": "command", "command": "<pb> hook post-tool-use-failure", "async": true }] }],
    "SessionStart":      [{ "hooks": [{ "type": "command", "command": "<pb> hook session-start" }] }],
    "SessionEnd":        [{ "hooks": [{ "type": "command", "command": "<pb> hook session-end" }] }]
  },
  "permissions": { "allow": ["mcp__plugin_patchbay-worker_patchbay__report"] },
  "statusLine": { "type": "command", "command": "<pb> statusline --then-user" }
}
```

`permissions.allow` also holds the step's own rules. The run plugin's `report` tool is `mcp__plugin_patchbay-worker_patchbay__report` (plugin `patchbay-worker`, server `patchbay`; the exact name was checked against 2.1.296 when the run plugin was named `patchbay`, and is checked again once the worker plugin carries the MCP server); without the allow rule it raises a `PermissionRequest` in `default` mode.

| Event | What Patchbay does | If the daemon is unreachable |
| --- | --- | --- |
| `PermissionRequest` | Opens a `permission` ask, waits for the queue, then replies `{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"\|"deny"}}}`. Claude's own dialog shows meanwhile in a terminal run, whichever answers first wins; a headless run (`-p`) has no dialog and the reply decides: `allow`, or `deny` with the person's text as `message` and no `interrupt`. Each request runs a fresh hook process, and a session has at most one open at a time: Claude asks for parallel tool calls one after another, so the next request's `PreToolUse` comes only after the previous tool's `PostToolUse`. The payload has no `tool_use_id`; the open ask is the session's only one, and it closes one of three ways: the queue answers (the hook replies); a person answers Yes in the terminal, Claude runs the tool and leaves the hook running, and the session's next `PostToolUse` with the same tool and input, or `PostToolUseFailure` when the approved tool fails, closes the ask `via: terminal` and releases the hook, which exits printing nothing; or a person answers No or presses Esc, Claude sends the hook SIGTERM, interrupts the turn and appends `[Request interrupted by user for tool use]` to the transcript, which closes the ask `via: terminal`. When Claude Code itself exits, the hook also gets SIGTERM, but `SessionEnd` follows within the same second and the transcript gets no interrupt line: the run's end closes the ask (no event), and a later answer is rejected. A reply printed after a terminal Yes is ignored. Exit code 2 is ignored for this event. | Print nothing, exit 0: Claude asks in the terminal |
| `PreToolUse` (`AskUserQuestion`) | Opens a `question` ask per question, one after another: its text the header, question and option descriptions, its choices the option labels. After the last answer, replies with `permissionDecision: "allow"` and `updatedInput` holding the questions and their `answers`, each one string: the choice, the text, or the choice with the text on the next line (a multi-select's several picks are typed). A hook that goes away closes the open ask with no answer | Print nothing, exit 0: Claude asks in the terminal |
| `Stop` | `TurnEnded`. Blocks with `{"decision":"block","reason":…}` until the handoff is valid (and a route step has reported), at most 2 times per run (D23). The block re-prompts with the reason; the next stop carries `stop_hook_active: true`. Claude Code caps blocks at 8 in a row. In a terminal run a stop that passes ends the terminal only once the turn is over, told by the transcript as for the Conductor ("Typing into the Conductor", below), since the repo's own `Stop` hooks can send the agent on. A block that the model has replied to since no longer counts, as Claude Code doesn't write a `stop_hook_summary` for every one; an interrupt or an API error leaves the terminal to the person, and a run with no transcript ends at once. A skill that ran in a forked context ends its turn with only the command's output, which says as much. Whatever the transcript leaves out, a run doesn't stay live with nothing to do: if no line since the `Stop` shows the turn going on, nothing was typed since, and the terminal sits idle for 30 s, it ends too (#532). In a terminal run its `last_assistant_message` is the run's reply; a session's handoff is the last one (D36). The Conductor's is never blocked, and its turn is over only once every other `Stop` hook has run too ("Typing into the Conductor", below). | Allow the stop, with one warning on stderr. No hook spool: until M2's shim, a daemon restart ends a live interactive run as `paused` and its `exited` ask stays open; Continue resumes the session (`--resume`) |
| `StopFailure` (the Conductor's, any error) | Its turn is over. A session run live on it exits, and its `exited` ask opens, unless a queued message's turn follows. Claude Code doesn't wait for this hook as it does for `Stop`: it can come after that turn began, and the transcript tells whose it is | The turn stays open until the next `Stop` |
| `StopFailure` (`rate_limit`) | `LimitReached`. If Claude Code won't wait out the reset, the run exits and a `next` ask opens (`limit`); continue after the reset answers it (D37). Output is ignored by Claude. | Queue to disk |
| `Notification` `quota_auto_resume_*` | Shows "waiting for the limit" on the run while Claude Code waits; `_stale` and `_disabled` mean it won't | Queue to disk |
| `Notification` `idle_prompt`, `agent_needs_input` | The run is waiting: a status, not an ask (D15). `idle_prompt` fires 60 s after a finished turn (after `Stop`), never after an interrupted one | Queue to disk |
| `Notification` `permission_prompt` | Marks the open `permission` ask "also in the terminal" | Queue to disk |
| `UserPromptSubmit` (the Conductor's only) | On a session phase with no run live, a turn typed into the Conductor: the person's Continue, or the answer to the open `next` ask (`via: terminal`), whose run is this turn. The hook waits until the run's start is recorded. Anywhere else it records nothing, nor for the launch's own message, nor for a `<task-notification>`, with which Claude Code starts a turn itself when a background task ends: that turn is no run. Claude Code fires it as a message is submitted, so one sent during a turn fires it before that turn's `Stop` | The turn goes on, unrecorded |
| `wake` (the Conductor's only: `SessionStart`, `UserPromptSubmit`, `Stop`, `asyncRewake`) | Held until there are milestone notes, whose text it exits 2 with ("Waking the Conductor", below) | Exit 0: nothing wakes |
| `SessionStart` | Binds the session id to the run (`SessionBound`) | Queue to disk |
| `SessionEnd` | Tells a clean exit from a crash: a terminal that ends without it exited abnormally. `reason` is `prompt_input_exit` for `/exit`, `other` for SIGTERM, a closed window or the end of a `-p` run; `kill -9` sends none | Queue to disk |
| `PostToolUse`, `PostToolUseFailure`, `SubagentStop` | Liveness, activity, and a Claude Code workflow's agents as child spans. `PostToolUse` or `PostToolUseFailure` also closes an open `permission` ask that a person answered Yes in the terminal, when its tool and input match the ask's (hooked only in a terminal run, `async`) | Queue to disk |

- **Typing into the Conductor** (checked on 2.1.358): only a run's message is typed, and only into an idle Conductor, with no notes on their way to it ("Waking the Conductor", below). One sent during a turn is answered in that turn or right after it, and its `UserPromptSubmit` comes before the earlier turn's `Stop`, so no hook would tell whose turn ended. A `Stop` doesn't end a turn: Claude Code runs the repo's own `Stop` hooks beside Patchbay's, for as long as they take, and one that blocks sends the agent on with no `UserPromptSubmit`. The turn is over once the transcript's `stop_hook_summary` line says that all of them ran, unless a line with `hookFeedback` for `Stop` came before it (one blocked) or its own `hookAdditionalContext` isn't empty (one gave the agent more); until then the run is live and nothing is typed. `hookErrors` doesn't tell, since a hook that fails without blocking fills it too. `preventedContinuation`, a `turn_duration` line, which not every turn has, or the notice that a hook blocked too many times in a row ends it whatever the hooks said. So do an interrupt line, also while the hooks run, and a `StopFailure` (an API error sends no `Stop`). The transcript's `queue-operation` lines tell what became of a message sent during it: `remove` when the turn took it in, `dequeue` when it left the queue once that turn was over, which no hook announces. All that leave it together, a `dequeue` each, share one turn and its one `Stop`, so the last turn decides, never a count. The lines' times don't tell their order: a `dequeue` can stand in the file before the line that ended the turn before it, stamped some milliseconds earlier or later than it. What ended the earlier turn always stands before the `user` line with which the next one begins, so that line parts the two. The transcript's `isApiErrorMessage` line tells whose `StopFailure` it is the same way, since Claude Code doesn't wait for that hook. A message that left the queue at an interrupt and has no `user` line 1 s later got no turn. Nor does one that a `UserPromptSubmit` hook of the repo's refuses: a line with `promptSubmitEnding` tells, before Patchbay's own hook is heard or after, and a run that began with it exits with an ask. `/clear` and `/resume` fire `SessionEnd` before the other session's transcript grows, so its older lines count neither as turns nor as the run's use; a run's use is its part of each session it was in, and a resumed session's first status line has what it cost before. Nothing is typed while anything waits there. A queued slash command fires `UserPromptSubmit` only as its own turn begins, about 0.1 s after its `dequeue`, and one that Claude Code runs itself (`/compact`, `/export`) fires neither that nor a `Stop`. A session run ends when the turn of its last message does; an interrupted one stays live for the next message, and a background task's turn counts for none. Esc before any output leaves no trace anywhere, so after an Esc or Ctrl-C sent to the terminal, one that is still for 3 s ends the turn too, as it does a command that Claude Code runs itself and a message sent during a turn that no line tells of, unless a permission or question waits; stillness alone never ends any other, since with `prefersReducedMotion` a `claude` at work, or showing a dialog, draws nothing for as long as it takes. A session run waits as pending until its turn begins, and its start restore point is taken right before its message goes: a pause or an exit meanwhile keeps the message, and `patch.interrupt` ends the earlier turn it waits for, which records nothing. A launch's own message has 30 s to begin its turn; past that (a login or trust screen) nothing is typed and the run fails to start, with an ask that says to look at the Conductor. So it is for a Conductor opened with no message, as after a daemon restart, that has run no hook 30 s after it opened; an Enter sent again (below) stops there too. While `claude` starts, a paste stays in the input box and its Enter is lost, so Enter is sent again until the message's `UserPromptSubmit` comes, 30 s at most; never under a turn, where an Enter grants an open permission dialog. A session has a transcript, and `--resume` finds it, only once it got a message and until Claude Code deletes it for its age; with none, the Conductor opens afresh, and is given the brief before its next message.
- **Waking the Conductor** (checked on 2.1.358): a milestone note is never typed. The Conductor's settings run `patchbay hook wake` with `asyncRewake: true` on `SessionStart`, `UserPromptSubmit` and `Stop`, so Claude Code runs it in the background. It calls `run.hook`, which the daemon answers only once it has notes, with their text, or to let the hook go. Given the text, the hook writes it to stderr and exits 2, and Claude Code takes it as a turn of its own as soon as it is free: at once when idle, else after the turn under way or once an open picker closes; a draft in the input box stays. That turn fires `UserPromptSubmit`, its prompt a `<task-notification>` holding the text, and `Stop`, so it is no run's. `rewakeSummary` and `rewakeMessage`, which the docs don't list, name it in the chat; without them it reads as a blocking error.
  - The daemon keeps only the newest hook and lets the one before it go (exit 0). A waiting hook survives an interrupt and an API error, which run no `Stop`, and `UserPromptSubmit` and `SessionStart` arm the next.
  - Claude Code ends a hook at its `timeout`, in silence: it is enforced on `asyncRewake` hooks too, and is 600 s unless set. Patchbay sets 2 000 000 s, about 23 days, under what a timer of 32-bit milliseconds holds. Notes made once a hook is gone wait for the next.
  - Claude Code stops waking after 8 hooks in a row that exit 2 as soon as they start, so a hook is given nothing until it has waited 3 s. What came meanwhile goes together, up to 9 000 characters a wake, under the 10 000 that Claude Code shows whole.
  - Notes are written to the patch's `conductor/notes.json` as their event is recorded, and kept there until the Conductor's `UserPromptSubmit` holding them, or a `Stop`, tells they were taken. A Conductor or a daemon that ends first leaves them to be told again. A session phase drops those no hook was given.
  - While notes are on their way, for 30 s at most, no run's message is typed.
- **The user's own hooks still run.** Claude Code adds `--settings` hooks to those from `~/.claude` and the project. `detect()` lists them, first-run and the step view show them, and a user `PermissionRequest` hook that answers first is flagged as bypassing the queue.
- **Statusline:** `--settings` replaces the user's statusLine, so `patchbay statusline --then-user` reads the user's command from their settings files itself (user, then project and local, in Claude's precedence order). It forwards `rate_limits.five_hour` / `seven_day` (`used_percentage`, `resets_at` in Unix seconds) as `LimitReading{source: "statusline", as_of}`, then runs the user's command and prints its output. In a Patchbay run (`PATCHBAY_TOKEN` set) it also sends the payload to the daemon as `run.hook` with event `statusline`, so an interactive run's `done` frame gets the session's `cost.total_cost_usd` (its turns and tokens come from the transcript). Windows appear for Pro/Max after the first response and may be missing.
- **Allow for this session:** the `PermissionRequest` reply carries `decision.updatedPermissions: [{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"touch:*"}],"behavior":"allow","destination":"session"}]`; later matching calls skip the hook and the permission mode stays. Patchbay builds the rule itself: Claude Code's own `permission_suggestions` can be broader (for a Bash `touch`, `addDirectories` and `setMode: acceptEdits`), and echoing them back switches the session to accept edits. The rule's breadth: Bash is the command and its subcommand (`cargo test:*`, so `cargo publish` still asks; a plain first word only, else `./x.sh:*`), a compound command (`&&`, `|`, `;`, `$(…)`, backticks, newlines) its exact text; a file tool the file's directory, recursive (`crates/pb-core/src/**`), or the exact path for a file at the workdir root or outside it; WebFetch `domain:<host>`; any other tool its name alone. A resumed run is a new Claude process and may ask again; rules that outlive the session are a step's `permissions` (D15).
- The undocumented OAuth usage endpoint is off by default and labelled unofficial.

**Checked on 2.1.296 (spike #129).**

| Question | Answer |
| --- | --- |
| How long can a blocking hook hold Claude? | As long as the queue takes: held 64 s; the hook timeout goes up to 86400 s |
| A late queue answer after a terminal answer? | Yes in the terminal: the tool runs, `PostToolUse` fires (`PostToolUseFailure` if the tool fails), the hook keeps running and its later reply is ignored. No or Esc: SIGTERM to the hook, the turn is interrupted |
| Two identical tool calls in one message? | Asked one after another, never both open; each tool's `PostToolUse` comes before the next `PreToolUse` |
| SIGTERM from a No, or from Claude Code exiting? | Exiting: `SessionEnd{reason: "other"}` in the same second, no transcript line. No or Esc: no `SessionEnd`, a `[Request interrupted by user for tool use]` line |
| Does a hook report an interrupt? | No, and no `idle_prompt` follows; the transcript gets a `[Request interrupted by user…]` line |
| Allow for this session? | `updatedPermissions` with an `addRules` rule, `destination: "session"` |
| Does the user's `defaultMode` apply? | Yes, unless `--permission-mode` is passed |
| Fork with a chosen id? | `--resume A --fork-session --session-id N`; `SessionStart.source` is `"fork"`; A is untouched |
| Resume from another folder? | Works; "only from the run's own workdir" is Patchbay's rule |
| The `report` tool's name and permission? | `mcp__plugin_patchbay_patchbay__report` (run plugin then named `patchbay`); asks in `default` mode unless allowed in `--settings`, didn't ask in `acceptEdits` |
| Stop blocks per run across terminals (D23)? | Patchbay counts them per run: `--resume` keeps the session, which `SessionBound` ties to the run. Whether Claude Code's own 8-in-a-row count carries across a resume was not checked |
| Headless (`-p`)? | Every hook fires and `PermissionRequest` blocks and answers; `AskUserQuestion` isn't available. stream-json `system/init` carries `session_id`, `permissionMode`, `claude_code_version`, `mcp_servers`; `rate_limit_event` carries `resetsAt` and `utilization` per window |
| Settings merge? | The user's hooks run alongside ours, our `statusLine` replaces theirs, the user's MCP servers and plugins load too; a plugin's `SessionStart` hook fires next to the settings one |
| Plugin per run? | `--plugin-dir` loads its hook, its skill (as `/patchbay-worker:<skill>`) and its MCP server |
| `claude --bg`? | Works with our hooks but moves into `.claude/worktrees/` before writing, so it doesn't fit Patchbay's workdirs |
| WCP levels (Weft/WCP v0.1 §8.1) | L0 observe: every hook. L1 inject: `PostToolUse` `additionalContext` reaches the agent. L2 block: `PreToolUse` `permissionDecision: "deny"` + reason reaches it as the tool's error. L3 refuse stop: `Stop` `decision: "block"` |
| Not tested | The `Workflow(<name>)` allow rule (M1, with Claude Code workflow steps); `StopFailure` (`rate_limit`) and `Notification` `quota_auto_resume_*`, which need a real limit (#27); `patchbay report` through Bash and whether it needs a `Bash(patchbay report:*)` allow rule, only the MCP `report` tool was checked (#12, #145) |

## Codex and ACP adapters

Both come after M0. Codex starts with a spike, because the current plan may not work.

- **Codex (M1).** The plan: Codex runs in the PTY, with `codex app-server` for exec/patch approvals and `account/rateLimits/read` + `…/updated`. Risk: app-server serves its own sessions, so it probably won't see approvals from the TUI session in the PTY. **Spike before M1 planning:** confirm, or drive Codex entirely through app-server and render its output. Limit windows are matched by `windowDurationMins`; a missing window isn't shown.
- **ACP (M2).** `session/request_permission` → `permission` ask. `usage_update` gives context only; plan limits are estimated and shown with `~`.

## Workdirs, terminals and recordings

Every patch gets its own workdir, every run boundary a restore point, and every terminal, a run's or the patch's own, is recorded as raw bytes, so History can replay exactly what the terminal showed.

**Workdirs (D24)**

- `worktree` (the default in a repo): `~/Library/Application Support/Patchbay/worktrees/<repo-dir>-<hash6>/<patch-name>/`, overridable per repo for new patches. `<repo-dir>` is the repo's folder name, readable in Finder; `<hash6>` is the first 6 hex characters of the sha256 of the repo's path, so two repos with the same folder name don't share a folder. Branch `pb/<patch-name>` unless `patch.start` names one. Creating one first adds `.patchbay/handoffs/` to `$GIT_COMMON_DIR/info/exclude` (once), which covers every worktree without touching committed files. Created with `git worktree add -b <branch> <path> <HEAD sha>`; an existing branch or path is never reused by accident: start picks the first free name of `<patch-name>`, `<patch-name>-2`, `<patch-name>-3`…, before the patch opens. A start that asks to reuse an existing branch gets it checked out in a fresh worktree (`git worktree add <path> <branch>`) and is refused while another worktree holds that branch, naming the open patch if one does. The patch asks for it with `patch.start`'s `reuse_branch`; the branch is a local one, else `origin/<branch>`, which a new local branch tracks (nothing is fetched). A branch being rebased or bisected in another worktree counts as held, and a name that differs from the branch only in case is refused, since a disk that folds case would check it out twice. Patchbay didn't make that branch, so deleting the workdir keeps it, and only files, a lock and commits on a detached `HEAD` count as unfinished work. At start Patchbay asks whether to carry uncommitted changes from the main checkout over.
- `copy`: an APFS clone (`cp -c -R`) of a folder without git.
- `dir`: a new empty folder, or an existing folder in place, chosen explicitly at start and locked to one patch.
- The path never changes while the patch is open, and a run always continues from it: Claude Code resumes a session from any directory and then works there. Fan-out lanes get their own workdir each, from the patch's.
- **Environment (D42):** Patchbay runs none; a repo's setup is its workflow's first step. A workdir that can't be made opens a `failed(workdir)` ask, and the daemon tries no more until it is answered.

**Restore points (D40)**

- A restore point is a commit of the workdir made with a private index of its own in the git dir (`add -A`, `write-tree`, `commit-tree`), leaving out `.patchbay/handoffs/`, ignored files and untracked files over a size limit, and stored under a private ref in the workdir's own repo: `refs/patchbay/<patch>/<run>/start` and `/end`; a restore first saves the state it replaces under `/replaced`, and a retried restore keeps that run's first `/replaced` point, so a restore that failed partway never overwrites it with the half-restored tree. The user's branches, index and `HEAD` are never touched, and no history is added. Each point's parent is `HEAD` and its author and date are fixed, so the same tree on the same `HEAD` is the same commit; nested repos are recorded as gitlinks. A new private index starts from `HEAD`, so a tracked file `.gitignore` now matches is still recorded. Restore point commands run no user hook and ignore `core.autocrlf`, so a file comes back byte for byte. A `dir` workdir in a repo subfolder records only the subfolder.
- Taken when a run's first terminal starts and when the run exits or is done; the daemon sends it with the result command. The review page diffs a run's `start` and `end`; Rerun with `from_start` restores the workdir to where its step last started. Close with `delete` removes the patch's refs with its workdir.
- A `dir` workdir outside git, or in a folder its repo ignores, gets a private repo beside it, `<data>/patches/<id>/restore.git`, used the same way and for the patch's whole life. It is made beside that path and renamed into place, so a crash never leaves half a repo; a broken one that holds points is an error, never replaced.

**Services (D42, later)**

- A service runs in a terminal like a step, recorded. It's ready when its `ready` check passes, and it stops when the phase ends.

**Terminals (`pb-pty`)**

- `TerminalHost`: `spawn`, `write`, `resize`, `kill`, `subscribe`, `reattach`. M0 runs in-process with portable-pty; M2 swaps in the shim.
- The person can attach to a run's terminal and type at any time; typing answers the run's open ask (D38). `patch.interrupt` sends the harness's own interrupt (Esc for Claude Code) and records `Interrupted`. No hook reports an interrupt the person types themselves and no `idle_prompt` follows it, so the adapter reads it from the session's transcript (§ Claude Code adapter). On Continue, the diff since the last restore point goes into the message ("You changed: …") when the person edited files meanwhile.

**Patch terminals (D54)**

- A patch has terminals of its own beside its runs': the **Conductor** (D53), opened with the patch and kept for its whole life, and the person's **shell tabs**. `TerminalOpened` and `TerminalClosed` record them in the patch's log.
- A shell tab is the user's `$SHELL` in the patch's workdir, on its branch, opened by `terminal.open` and closed by `terminal.close`. It outlives an app quit; closing the patch kills it.
- The Conductor runs on its harness session; after a daemon restart it resumes it with `--resume`. On a session phase its turns are the phase's runs, so each turn takes its restore points as a run does.
- Patch terminals have no run key, restore points of their own or handoff, no handoff gate ends them, and run caps don't count them.
- The **main Conductor** (D56) is the daemon's, not a patch's. Its terminal holds a token and `PATCHBAY_MAIN_CONDUCTOR`: `initialize` with it makes the connection the main Conductor's. It is launched with `patchbay mcp`: the reads, and starting, answering, continuing, following up, interrupting, pausing, resuming, closing and reopening on any patch, recorded `by = main-conductor` through `mcp`. `patch.forget` is refused, and so is a close that would delete unfinished work, with or without `confirm`. It is no person for caps (D22), and on a paused patch it answers an ask only with Close; for any other answer it resumes the patch first. With the variable set the CLI refuses every command that acts. Its hooks only tell the daemon which session it is on. Patchbay's tools need no permission answer; its other permissions and its questions are answered in its terminal. `patchbay attach --conductor` opens it and attaches.

**Recordings (D9)**

- While live: `recordings/<terminal>.pbrec`, append-only JSON lines, each a frame of `{v, seq, t, bytes_b64}` and an optional `kind` (`warning`, or `done` with the run's cost, time, turns and tokens, or exit or signal, and `ended` (`paused`, `not_started` or `error`) for a run that didn't finish: the last frame of a step's recording; a patch terminal's goes on past it, until its `exit` frame, since a session's runs are all turns of the Conductor's). `bytes_b64` always holds the text shown, so a plain client prints it; the file's schema is `schema/recording.json`. The same stream feeds subscribers.
- When the terminal exits: compressed with zstd. A crash leaves at most the last partial frame, which is dropped on read.
- A keyframe (the full screen) is stored every 60 s or 1 MB of output, so seeking replays from the nearest keyframe.
- `patchbay export <terminal>` writes asciicast v2. Kept 30 days by default.

**Rendering (`pb-term`)**

- One `libghostty_vt::Terminal` per attached terminal in the UI, drawn as a GPUI element: glyph atlas via GPUI's text system, selection, scrollback, links, IME via GPUI input handlers.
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
6. Observability: `tracing` spans `patch{id}` > `run{key}`, nested like the run tree; JSON logs; `patchbay doctor` dumps them. History reads the same tree, shaped like OpenTelemetry's GenAI agent spans.
7. UI is a projection: GPUI entities hold view state only; domain state comes from subscriptions; styling only through `pb-theme` tokens.
8. Config: typed `serde` structs with defaults; one settings file, one schema.

**Test order in every PR:** failing tests named after the issue's acceptance criteria → implementation → refactor. CI checks that the PR adds tests.

| Tier | Tooling | Covers | Runs |
| --- | --- | --- | --- |
| Unit | `cargo nextest`; given/when/then helpers for the decider; `proptest` for validation and the two properties (D43); `insta` for protocol JSON and TOML round-trips | `pb-core`, `pb-proto`, codecs | Every save and PR |
| Integration | `tools/fake-agent` in a real PTY through `patchbayd`; temp git repos; deterministic simulation: the daemon on fake ports and a fake clock, killed at every event boundary, must recover to the same state (D43) | Daemon, RPC, PTY, store, recording, git, recovery | Every PR |
| End-to-end | Pinned `claude` CLI + `tools/mock-anthropic` with env isolation | Hook, permission, Stop and statusline contracts; drift between Claude versions | Every PR (pinned); nightly (`latest`) |
| UI | `TestAppContext`; `insta` snapshots of view models; screenshots later | Views, keyboard paths | Every PR |
| Manual | The clickable prototype; release checklist | Feel, density | Before milestones |

- **E2E isolation:** `just e2e` installs the pinned `claude` under `target/` and starts `patchbayd` with a cleared environment: `ANTHROPIC_BASE_URL=http://127.0.0.1:<port>`, a temp `HOME` whose `.claude.json` is past the first-run screens, a temp `PATCHBAY_HOME`, `DISABLE_TELEMETRY=1`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, a canary API key, `NO_PROXY=127.0.0.1`, hooks via `--settings`, sanitised `PATH`.
- **`mock-anthropic`:** gives a JSON script's assistant turns in order, checks each `tool_result` before advancing, answers side calls (token counts, session titles) without using up a turn, and refuses anything else. A record mode (passthrough proxy) that turns a real session into a script comes later.
- **CI** (GitHub Actions; ubuntu for non-UI crates, macOS for pb-theme, pb-term, pb-ui on path change or main, D29): `fmt`, `clippy -D warnings`, `nextest`, `cargo-deny` (licences, bans), `cargo xtask check-deps` (dependency rule), schema and protocol snapshots, the e2e job, `cargo-machete`.

## Agent development framework

Agents build Patchbay through the same gates Patchbay puts on its own agents. One issue = one crate (two at most), one behaviour, about 400–1000 lines including tests, acceptance criteria written as test names.

| Piece | Content |
| --- | --- |
| `CLAUDE.md` + `AGENTS.md` symlink | Under \~150 lines: what Patchbay is, crate map, dependency rule, TDD order, CUPID, `just` commands, "never edit generated files", the Rust and GPUI conventions agents need, and a pointer to `ARCHITECTURE.md` |
| `.claude/skills/` | Stages: `plan` (issue → `.work/plan.md`, interviews the human, no code) · `build` (red tests, then green, then refactor) · `qa` (fresh context; edge-case tests) · `inspect` (fresh context; CUPID, dependency rule, test quality, naming; findings only) · `resolve` (fixes qa and inspect findings, opens the PR). `ship` chains them. `gpui` holds the UI rules and loads on UI paths. Stages hand over through `.work/` in the worktree, in the handoff format of § Runs and handoffs. |
| `cargo xtask ship` (`just ship-stages`) | Runs `build` → `qa` → `inspect` → `resolve`, each as a fresh headless `claude -p` with a JSON-schema result. Each stage loads only the project's config (no user MCP servers, plugins or skills), with its model and effort set per stage (`SHIP_<STAGE>_MODEL`, `SHIP_<STAGE>_EFFORT`; default `opus`, `medium`). Logs stream to `.work/logs/run-<k>/`; a small fix rechecks only `inspect`, a larger one `qa` and `inspect`, at most 3 rounds, counted in `.work/rounds` once each round's `resolve` returns, so a resume doesn't reset them (starting from `build` does). A recheck round (`.work/rounds` at 1 or more) reviews only the diff since the previous report's `Reviewed:` commit. qa blocks only on bugs a person hits in normal use or a broken acceptance criterion; the rest are known gaps listed in the PR. The run ends with a cost, time and token summary per stage. |
| `.patchbay/workflows/bouncer.toml` | A second way to ship, to compare with `ship`: prep → **verify first** (a fresh agent writes the acceptance tests red and locks them) → **builder** (one agent plans and builds) → **gate** (`just gate`; red goes back to the builder's session) → **door** (a shell step, no agent) → **glance** (Sonnet) or **patdown** (Opus), a fresh agent that reviews and attacks the diff and fixes nothing → pull request (a shell step, which names the reviewers; red CI goes back to the builder). The door picks patdown when the change touches `pb-core` or `pb-store` (stored events), `pb-proto` or `schema/`, `pb-daemon`, `pb-git`, or what checks the work (`.claude/hooks/`, `.claude/settings.json`, `tools/xtask/`, `.patchbay/workflows/`, `.github/workflows/`, `.config/`, `justfile`, the skills `verify`, `inspect` and `qa`), when the issue says `Risk: high` or carries `stored-format`, and when it can't read the issue, its risk rating or the diff; it looks again after every round. Skills `builder` and `verify`; step caps bound the rounds. |
| `/pick <n>` + `cargo xtask check-draft <path>` | `.claude/skills/pick/` reads an issue and suggests a workflow (`bouncer` unless it states a reason) or drafts `.work/pick/issue-<n>.toml` for a shape none covers, and starts nothing without a yes. `check-draft` is the floor a draft keeps, so its author cannot write itself an easy exam: a valid workflow; every path to the shell step that opens the pull request passes `just gate` and then a reviewer: a route step copied unchanged (id, label and `max_runs` aside) from one a repo workflow passes on to its pull request, sending findings to an agent step or an end; shell steps copied unchanged from repo workflows; no `max_runs` over the repo's highest, `max_phases` 1, no `[conductor]`, no `permissions.allow`, and no step on a skill that opens the pull request itself (`project:resolve`, `project:ship`, `project:autoship`). It does not read what an agent step is told. |
| `cargo xtask ledger` (`just ledger`) | A row per run of this repo's patches, with the workflow of its phase, to judge a change to the meta-harness (or compare workflows) by time, rounds and tokens. Reads Patchbay's patch logs, Claude Code's transcripts (turns and tokens, subagents' included) and git, and changes none of them. Rows live in the main checkout's `.ledger/runs.jsonl` (git-ignored) and outlive their sources. A row's version is a short hash of `.claude/`, `.patchbay/`, `CLAUDE.md`, `justfile` and `tools/xtask/` at the commit the patch started from. |
| `cargo xtask vt` (`just vt`) | Downloads the pinned, prebuilt libghostty-vt for this machine into `target/vt`, so nobody needs Zig. Accepts only the SHA-256 committed in `tools/xtask/vt.sha256`; a wrong one fails and leaves nothing. The archives are releases of this repo, made by `.github/workflows/libghostty-vt.yml` when it is run by hand. |
| `cargo xtask packet <n>` | The lower half of a PR body, under the written **What changes for you** and **How it works**, so a person can decide the merge. **Check before merging** (open findings, no review, `.work/resolve.md`'s own list, size over budget, older tests edited or removed, acceptance tests or gate not met; else "Nothing"), then `.work/resolve.md`'s **Try it**, then folded for reviewers: the findings, open ones first; added lines against the issue's size; changed files outside its declared ones; which acceptance tests are written; the gate's record; runs and tokens from the ledger. A `qa`, `inspect` or `verify` report counts as a review. From counts, names and repo paths only, with no absolute path; a field with no source reads "unknown". |
| `.claude/settings.json` | PreToolUse on Bash → `hooks/merge-guard.py`: a run working on its own (a workflow step, marked by `PATCHBAY_HANDOFF`, or a `ship` stage, marked by `SHIP_STAGE`) is refused `gh pr merge`, a merge through `gh api` and a push to `main`; a session the person types into is not. A guard rail, not a wall: only an account without merge rights closes it. PostToolUse on `*.rs` → `cargo check -p <crate>`. Stop → `just gate` must pass, or block with the failures. The gate runs `just lint`, then `just test-since-green` (a passing `test`, `test-touched` or `test-since-green` run is the worktree's green mark), and records the tree with the merge base: the same pair is not checked again, except for `tests-first`, which reads the commits. It fails first when a test locked with `cargo xtask lock` (`.work/locks.json`) changed, is gone or gained `#[ignore]`. `pb-daemon`'s integration tests run here only for changed test files; CI runs the full suite. `env` makes nextest and cargo print only failures in Claude sessions. |
| `.github/` | Issue form `ISSUE_TEMPLATE/task.yml` (Behaviour, Spec, Design, Acceptance tests, Size, Files, Blocked by, Risk, Out of scope, Reference). Size, Files, Blocked by and Risk are the issue's contract; `cargo xtask ready <n>` checks it before a patch starts · labels `crate:*`, `epic`, `ui` · CI workflows (D29) · PR review agent. No PR template: the PR checklist lives in `CLAUDE.md`, and CI checks that a PR adds tests. |
| GitHub Project | Board fields Status, Workstream, Size (D27). An issue moves to Ready when its blockers are closed. |
| `justfile` | `test`, `test-touched`, `test-since-green`, `gate`, `e2e`, `ui`, `gallery`, `shots` (gallery entries to PNG in both themes, off-screen), `gen` (tokens, schema), `lint`, `ledger`, `wt-new` / `wt-done` (worktree per issue in `.worktrees/`) |
| Dogfooding (M1+) | `.patchbay/workflows/patchbay-dev.toml`: Plan → Tests (red) → Implement → nextest, reviewed by a judge and then by you; `ship = "pr"`. Driven from Claude Code through `patchbay mcp` until the app is ready (D47). |

When dogfooding, the repo's own Stop hook runs alongside Patchbay's handoff gate (D20). Both must pass for a run to finish.

## UI and theme

The UI is built on gpui-component and styled only through `pb-theme`, which is generated from `tokens.json`. No literal colours anywhere else.

**Theme (`tools/tokens2rust` → `pb-theme`)**

- Reads both themes from `tokens.json`. Must handle `{name}` aliases, `#hex` and `rgba()` colours, CSS multi-shadows (including the `0 0 0 1px` ring), and CSS font-family stacks. These are the theme codegen issue's acceptance tests.
- Type: JetBrains Mono for machine text (ids, paths, times, counts, the terminal), bundled (listed in `type.fonts`, OFL-1.1); interface text in the system font (`system-ui`, SF Pro), not bundled. Palette: Catppuccin, Mocha dark and Latte light, so the app sits beside the owner's Ghostty.
- Density: patch row 32 px, control 26 px, workflow graph step 154 × 50 px, graph panel 300 px.
- Amber `needs-you` is reserved for "needs you now". All text tokens meet their stated contrast rules in both themes.

**Components.** gpui-component provides the dock (resizable panels, draggable tabs), virtual table, list, select, input and code editor. Patchbay builds on them. The Instrument set (flat, hairlines, LEDs and meters; the rules are in the `gpui` skill's Look and feel): PatchList, PatchRow, PatchHeader, WorkflowGraph (steps, edges, ports, live state), TerminalPane (`pb-term`), AskRail, Key, Led, Meter.

**Porting the design system (D30).** The design system's components are React references; Patchbay rebuilds each one in Rust on gpui-component. What carries over exactly: tokens (codegen), each component's rules, and its props, which become the Rust builder API. Rendering and interaction (knob drag, fader, keyboard) are rebuilt. Components are ported when a milestone's screens need them. `just gallery` opens a window with every ported component in both themes, for side-by-side comparison with the design previews.

| Screen | Built from |
| --- | --- |
| Patches | A dock (D55): Toolbar + PatchList (two-line PatchRow) + TabBar (the Conductor, live runs, shell tabs, `+`) + TerminalPane + Rail widgets (Asks, WorkflowGraph vertical, Handoffs, Changes with the final diff, Links); Devices, read-only, hidden by default |
| New patch | Composer in the middle pane, which becomes the Conductor's tab on Start (#428) |
| Review | Run and phase diffs + AskRail (v0.2) |
| Plan | PlanInbox + WorkflowEditor (M1) |
| History | Prior (closed) patches, searchable, each read-only: the Conductor's transcript, the final diff, the handoffs (D55); Timeline + replay in M2 |
| Other | Settings, FirstRun, DeviceStudio |

**Keyboard:** ⌘K queue (↑ / ↓ select, 1–9, ⏎, Esc closes) · Esc never sends an answer; permission Deny is d · ⏎ / ⌥⏎ / ⌫ / → answer · ⌥1–9 takes · ⌘N new patch · ⌘T new shell tab · ⌘P search patches · ⌘↵ open step · ⌘⌥B / ⌘⌥I panels · ⌘S save workflow · ⌘, settings · Pop out ⌘O.

## Device packages v1

A device package is a device someone else wrote: a TOML manifest plus a script that reads JSON on stdin and writes JSON on stdout. Patchbay draws it with its own controls. (A **plugin** is the harness's word, for the bundle Patchbay passes to each run, D20.)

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
reads = ["workdir"]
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
- v1 enforcement: `runs` allow-list; cwd locked to the workdir; network denied via a `sandbox-exec` profile where possible, otherwise shown as policy, not enforcement.
- v2: the same manifest, with logic as a WASM component (WIT world `patchbay:device`) under wasmtime.

## Milestones

M0 is one patch end to end on Claude Code. Items 1–3a come first, in order; the rest follow in the order listed, each epic's sub-issues written when it is next (D33). It runs as two workstreams (D28); each item below is an epic issue on GitHub, split into sub-issues of one crate and one behaviour each.

**M0 — one patch end to end**

*Engine workstream*

1. Scaffold: workspace, CI (D29), justfile, `CLAUDE.md`, agents, issue form.
2. `pb-core` workflow model: IDs, outcome-routed edges, TOML parse/serialize, fingerprint, validation diagnostics + proptest.
3. `pb-core` Patch decider: decide, evolve and wants; runs and their states, outcome routing, run caps, the `next` ask and its five actions; then the handoff gate, the asks from the harness, and the lifecycle commands (D11, D22, D36–D38).
3a. Walking skeleton (D34): events as JSON lines, `pb-git` worktree workdirs and restore points, `patchbayd start` in the foreground running the daemon loop (stop with Ctrl-C, `patchbayd resume`; both gone since #250, D52), agent steps through `claude -p` with their session captured. Before it, the Claude Code hook spike.
4. `pb-core` asks: the four kinds, questions and permissions from the harness, a step's permission lists compiled into the harness's rules, autonomy (manual / auto / bypass) (D15, D38).
5. `pb-proto`: `initialize` with worker and operator scopes, `workflow.*`, `patch.*`, `ask.*`, `run.*`, `terminal.*`, `subscribe`; schema snapshot (D47).
6. `pb-store`: picks rusqlite or sqlx; event log with versioned events and upcasters, projections, replay from cursor. Until then a patch's log is a JSON-lines file (D34).
7. `pb-git`: workdir providers (worktree, copy, dir), branch naming, `info/exclude`, restore points under private refs, diff stat + unified diff (D24, D40, D42).
8. `pb-pty`: in-process `TerminalHost`, resize, input, raw-byte recorder with keyframes.
9. `tools/fake-agent` + integration harness (temp repo, daemon on a temp socket) + deterministic simulation (D43).
10. `pb-daemon`: RPC server, patch actors, wiring.
11. `pb-cli`: `hook` with the daemon-down policy, `statusline --then-user`, `init`, `start`, `status`, `watch`, `asks`, `answer`, `report`, `attach`, `export`.
12. `pb-harness/claude`: the per-run settings and plugin (hooks, MCP server, skills) with absolute paths, launch and continue specs, session capture, hook mapping, questions and permissions answered through hooks, handoff gate, statusline limits, user-hook detection.
13. `tools/mock-anthropic` + e2e: permission → allow → question → answer → handoff → handoff gate → shell step → loop once → interrupt and continue.

*TUI* (D52, epic #222), before items 5, 10 and 11 above, which it starts: `pb-proto` frames and the first methods, a person stopping a patch, the background daemon with patch actors, start/answer/stop over RPC, recordings and subscriptions, the CLI as a client, then `pb-tui`.

*UI workstream* (moved to M1 by D52; kept here for its order)

14. `tools/mock-daemon`: scripted `pb-proto` events for UI work.
15. `pb-theme` codegen from `design/tokens.json`; JetBrains Mono bundled.
16. Component kit, M0 set, + gallery.
17. `pb-term`: `libghostty-vt` → GPUI element.
18. `pb-ui` shell: toolbar, rail, RunMatrix, status bar, daemon connection.
19. `pb-ui` Terminal panel: live terminal, attach and type, interrupt.
20. `pb-ui` ask queue: permission, next, review, question; answers as a choice, text or both; keyboard.
21. `pb-ui` review page: the handoffs, a diff per run from restore points, the checks' results, comments sent back as Continue; for a reviewed step or a phase's end (D46).

*Both workstreams:* 22. M0 demo script + manual checklist, on the real daemon.

**v0.1 — stable for daily use (due 2026-11-09)**

Replanned on 2026-10-19 from what M0 had built: the owner uses Patchbay every day to build Patchbay. `patchbay` CLI and `patchbay tui` over the background daemon, Claude Code headless in worktrees, one ask queue (permission, `next`, review). Installed with `just install`; no packaging, no promise yet that later versions read v0.1's logs. Worked as three lanes so agents run in parallel, at most three open PRs at a time; lane 1 alone owns `pb-daemon`. Feature freeze 2026-11-05.

Replanned again on 2026-10-26: the TUI is good enough (#254 and #256 are done), so Claude Code itself becomes the next surface, through `patchbay mcp` and a plugin, and lane 3 starts the app (v0.2).

Replanned a third time on 2026-10-26: the workflow is offered, not forced. A plain prompt runs as a **session** (D38), a `success` end finishes without an ask (D36), and the first target is Patchbay building Patchbay: `/ship`'s later stages as `.patchbay/workflows/ship.toml`, in `auto` like `just ship-stages` today, tried first on what exists so its gaps set the backlog. Manual mode follows it; initialize scopes (#301) wait for M1 and `workflow.list` (#300) for the app.

| Epic | Lane | Issues |
| --- | --- | --- |
| #254 Daemon clients | — | done |
| #256 `patchbay tui` | — | done |
| #313 Drivers and finished phases | 1, 3 | lane 1: #309 sweep becomes phase, right after the dogfood run, while little else is open; lane 3: #310 `success` ends → #311 the session driver, in `pb-core`, then the app (v0.2); lane 1, after it: #312 `patch.start` and Follow up with a driver |
| #145 `patchbay mcp` and the Claude Code plugin | 2 | #302 read tools → #303 actions, refused inside a run → #304 plugin |
| #257 Dogfood and harden | 1 | first: #308, a dogfood run of `ship.toml` on a real issue, whose gaps become issues here; then #253, #194, #259, and the flaky tests #268, #278 |
| #255 Manual mode | — | #215 → #216 → #217 → #218 → #219, after the dogfood run; v0.2 unless a lane frees up first |

Done when `/ship`'s later stages run as a Patchbay patch started from Claude Code, a plain prompt runs as a session that ends finished, and `just smoke` passes.

Out of v0.1: the GPUI app (v0.2), interactive PTY runs and the terminal (v0.2), Codex and ACP, SQLite (JSON lines stay, D34), fan-out. M0's crate epics are closed as superseded; what they held is in the epics above or in later milestones.

| Milestone | Scope |
| --- | --- |
| v0.2 — the app (due 2026-11-30) | The Conductor first (#431): patch terminals and shell tabs, the Conductor per patch, its operator tools and title, milestone notes and `[conductor]`; then the layout (#431): the dock, toolbar and menu bar, the patch list and History, the tabs, the rail, the composer (#428) and notifications. The protocol pieces (#432) can run in a parallel lane. Manual mode (#255), unless v0.1 had room. The app against the real daemon, review first: theme · the shell over `pb-client` · the patch list (finished, needs-you) · the patch page and its terminal, with Pop out ⌘O (`patchbay attach`), over interactive PTY runs (D14), `terminal.attach` / `terminal.input` / resize and `pb-term` · review page with run and phase diffs over RPC (#306) · ask queue · `workflow.list` (#300) for the new-patch dialog · #234. Each component comes with the screen that needs it, gallery entry in the same PR; the mock daemon follows, for gallery states and screenshots. If it slips, the date moves; scope stays |
| v0.3 | To be planned |
| M1 — daily driver | Plan inbox (GitHub via `gh`, routing, batch start) · initialize scopes (#301), then worker MCP tools (#305) · Claude Code workflows inside a step · Codex spike, then the Codex adapter · workflow editor · step view · limits in the title bar · settings · first run · dogfooding begins |
| M2 — parallel at scale | Fan-out blocks (takes / parts, lane workdirs, pick and merge joins) · the script driver, after a spike, and `spawn` (D44) · overlap asks · History timeline + replay · shim `TerminalHost` · ACP adapter · device packages v1 + Device Studio |
| M3 — release candidate | Performance budgets (60 fps with 20 live terminals; idle CPU < 1%) · signing and notarization · auto-update · public repo |

Later epics, kept mid-level until they are next (D33): `message` and teams; the A2A harness and the A2A server (D45); the orchestrator, an RPC client that answers asks (D35, D47).

## Open questions

Each has the issue that settles it.

| Question | Settled in |
| --- | --- |
| `rusqlite` vs `sqlx` for `pb-store`. Leaning `rusqlite` + `refinery`, synchronous on a dedicated thread. JSON lines until then (D34). | M0 store epic |
| Interrupt for Codex | M1 spike |
| Can a TUI Codex session's approvals go through `codex app-server`? If not, drive Codex through app-server only. | M1 spike |
| Can Codex be pointed at a mock backend through a custom provider `base_url`? | M1 spike |
| Commit `.patchbay/handoffs/` per workflow? Default no (D8). | After dogfooding |
| Real per-workflow cost data to replace the sample estimates | Once History has enough runs |
| Trademark and domain check for "Patchbay" | Before going public (M3) |
| The script driver's language: JavaScript with Claude Code's workflow API (in QuickJS), or Starlark | M2 spike |
| A team's shared task list: a board built from events (maybe a device with a task view), or messages only | Teams epic |
| The orchestrator: model, lifetime, prompt, cost | Orchestrator epic |
| Workdir providers in `pb-git`, or a crate of their own | Workdir providers issue |

## Change log

| Date | Change |
| --- | --- |
| 2026-12-28 | One main Conductor per daemon, for work across every patch and repo (D56); D47 and D54 name it. New: `conductor.open`, `conductor.close`, `by = main-conductor`, a daemon log. Built after the patch page's tab bar (#435). |
| 2026-12-21 | `patchbayd start` and `patchbayd resume` are gone (#250): `serve` is the daemon's one command, and `patchbay` starts and answers every patch over its socket (D34 superseded by D52). |
| 2026-12-18 | App design session (#431, replaces #421, rewrites #428): every patch has a Conductor, one harness session for its whole life that does a session phase's work and directs a workflow phase's, acts like the person only when asked (`by = conductor`), gets milestone notes and titles the patch (D53); the Conductor and shell tabs are patch terminals (D54); the app window is a dock with a lean toolbar, tabs above the terminal, the final diff first and History of prior patches (D55). Rewritten: follow-ups go to the Conductor and a session phase's runs are its turns (D38); the Conductor may act on its own patch (D47); patch terminals end at no handoff gate (D14). New: `terminal.open`, `terminal.close`, `TerminalOpened`, `TerminalClosed`, `PatchTitled`, the workflow's `[conductor]` table. The name Conductor was chosen knowing conductor.build. v0.2 builds the Conductor first, then the layout. |
| 2026-10-31 | The Instrument look (#342, supersedes #114): Catppuccin palette, JetBrains Mono for machine text, flat panels with hairlines, LEDs and meters; `attention` → `needs-you`; § UI and theme components and screens rewritten. The native terminal moves into v0.2 (interactive PTY runs, `pb-term`, Pop out ⌘O); v0.3 to be planned. |
| 2026-10-19 | v0.1 milestone, due 2026-11-09: CLI + TUI over the daemon for the owner's daily use, in four epics (#254–#257) and three parallel lanes; M0's crate epics closed as superseded. |
| 2026-10-17 | M0's surface is a TUI over the daemon's RPC; the GPUI app moves to M1 (D52, epic #222). |
| 2026-10-15 | A Rerun from start whose restore fails opens a `next` ask, why `failed(restore)`, about the pending run, instead of ending `start` (#192). A retried restore keeps the run's first `replaced` point (D38, D40). |
| 2026-10-14 | No workdir environment (#182): setup, teardown, `$PORT` and the repo config's `[workdir]` are gone; a repo's environment is an ordinary step (D42, now "Services and outputs"). A patch's first run starts on `WorkdirReady`. Go to step and Follow up on a `failed(workdir)` ask retry it and count toward the 3 automatic retries, like Continue and Rerun (D38); Continue or Rerun text on one is the first run's note, after a Follow up's text. |
| 2026-10-11 | Spike #129 on Claude Code 2.1.296: the pinned version, with its payloads as fixtures in `pb-harness`. Launch always passes `--permission-mode`; a fork takes `--session-id`; the settings allow the `report` tool; a `permission` ask closes three ways (a terminal Yes by the next `PostToolUse` or `PostToolUseFailure`, which the settings now hook), and a session has one open at a time; "allow for this session" is an `addRules` session rule Patchbay builds; an interrupt fires no hook and no `idle_prompt`, and is read from the transcript; `SessionEnd` reasons and the 8-block Stop cap recorded; WCP L0–L3 reached. |
| 2026-10-10 | Patchbay v4, a thin core on harness primitives ([design](https://claude.ai/code/artifact/6d04dd08-930e-4c87-81ef-acf5f9a853ee), [user research](https://claude.ai/code/artifact/3c63c96d-0777-4e56-8fb8-f1b86bd22f4e)). New: harness primitives first, steps as skills, one plugin per harness (D49). Rewritten: a run is pending, live, exited or done, interrupt is the harness's own, and Continue on a done run is a new run on a fork of its session (D37); the `next` ask has six reasons and five actions, Continue, Rerun, Go to step, Follow up and Close, with no options table, suggestions or prefill (D38); only route steps must report an outcome (D36); only a person goes past a run cap (D22, D43); restore points are private refs in the workdir's repo, not a shadow repo (D40); `[workdir]` setup, teardown and `$PORT` move forward (D42); a step's permission lists compile into the harness's rules, and idle is a status (D15); the answer policy and budget leave the core for clients (D35). New in workflows: `skill`, `permissions`, edge `session`, `[workdir]`. Gone: stop causes, stopping, `StopRequested`, resteer, Stop and hand off, take-over and hand back, Set outcome, the suggestion table, `Prefill`, steering, the budget, the `idle` and `timeout` asks. A device someone else wrote is a device package; plugin is the harness's word. Settled by hand-run spike #129 on Claude Code 2.1.295. |
| 2026-10-09 | Remote hosts: the daemon runs where the agents run, clients reach it over any byte stream starting with `ssh <host> patchbay proxy`, the app never reads the daemon's filesystem, and the daemon and CLI stay Linux-clean (D48, D2; epic #160). After Orca, Zed, Claude Code Remote Control, Superset and Happy. |
| 2026-10-08 | A read-only observer scope next to worker and operator (D47), after WCP's observer role in [Weft](https://github.com/celador/weft). |
| 2026-10-08 | Patch lifecycle v3 ([RFC](https://claude.ai/artifact/LxZSw5CEFrxAbB29r7yajJ)). The engine is decide, evolve and wants; effects are computed, never stored, and recovery is the normal loop (D11). A run cap per step replaces edge loop caps and loop-edge detection (D22). Workdirs from providers replace worktrees as the general case (D24). New: one answer policy and a budget (D35); outcomes reported by command (D36); runs continue across terminals, with auto-resume (D37); everything that waits is an ask, and a decision point is the `next` ask with five answers (D38); close ends a patch and endings are workflows (D39); restore points in a shadow repo (D40), fan-out as a nested block (D41), services and outputs (D42), two properties (D43), topologies (D44), A2A at the boundaries (D45), review as a step setting (D46), every surface is a client (D47). Gone: the `review`, `pick` and `merge` step kinds, `loop_cap`, `LoopWithoutCap`, `FanoutNotClosed`, `discard`, `pause`, every effect event. |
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
- [gpui-component (crates.io)](https://crates.io/crates/gpui-component) · [gpui-component (GitHub)](https://github.com/longbridge/gpui-kit)
- [Paneflow: a native terminal for AI coding agents in Rust/GPUI](https://dev.to/arthurj-dev/building-a-native-terminal-for-ai-coding-agents-in-rust-gpui-2bg4)
- [Vibe Kanban architecture](https://deepwiki.com/BloopAI/vibe-kanban)
- [Zed extensions (WASM/WIT)](https://zed.dev/blog/zed-decoded-extensions)
- [Real Claude Code on a mock backend (clud #1323)](https://github.com/zackees/clud/issues/1323)
- [Actors with Tokio — Alice Ryhl](https://ryhl.io/blog/actors-with-tokio/)
- [CUPID — Dan North](https://dannorth.net/cupid-for-joyful-coding/)
- Decider pattern: Jérémie Chassaing, "Functional Event Sourcing Decider" · [fmodel's process manager](https://jsr.io/@fraktalio/fmodel-decider/doc)
- [Patch Lifecycle v3 RFC](https://claude.ai/artifact/LxZSw5CEFrxAbB29r7yajJ): the reasoning, prior art and walkthroughs behind D35–D47
- [Patchbay v4 design](https://claude.ai/code/artifact/6d04dd08-930e-4c87-81ef-acf5f9a853ee) and [what users say about parallel-agent tools](https://claude.ai/code/artifact/3c63c96d-0777-4e56-8fb8-f1b86bd22f4e): the reasoning behind D49 and the v4 rewrites
- [Claude Code skills](https://code.claude.com/docs/en/skills) · [Claude Code checkpointing](https://code.claude.com/docs/en/checkpointing) · [Agent Skills](https://agentskills.io)
- [Claude Code dynamic workflows](https://code.claude.com/docs/en/workflows) · [Claude Code agent teams](https://code.claude.com/docs/en/agent-teams) · [Claude Code sessions](https://code.claude.com/docs/en/sessions)
- [Anthropic: Effective harnesses for long-running agents](https://anthropic.com/engineering/effective-harnesses-for-long-running-agents) · [Anthropic: multi-agent research system](https://www.anthropic.com/engineering/multi-agent-research-system)
- [Codex app-server](https://developers.openai.com/codex/app-server.md) · [ACP prompt turn](https://agentclientprotocol.com/protocol/prompt-turn) · [A2A v1.0](https://aaif.io/blog/a2a-v1-0-a-builder-s-guide-part-1-discovery-tasks-and-clients)
- Candea and Fox, "Crash-Only Software" (HotOS 2003) · van der Aalst, workflow-net soundness (1997) · [Kubebuilder: controllers](https://book-v1.book.kubebuilder.io/basics/what_is_a_controller)
