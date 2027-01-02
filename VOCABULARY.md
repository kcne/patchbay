# Patchbay vocabulary

The names Patchbay uses for its own concepts, in code, UI, protocol, docs and issues. One concept, one word: when anything in the repo or on GitHub says it differently, this file wins and the other place gets fixed.

Each entry says what the thing is, then its names in code, and the words to avoid for it. To add or change a term, edit this file in the same PR as the code that needs it.

## Workflows

**Workflow**
A graph of steps joined by edges, stored as TOML in `.patchbay/workflows/`. A recipe; it never runs by itself. One workflow carried out on a patch is a phase. Optional: a plain prompt runs as a session.
Code: `Workflow`, `ValidWorkflow` (a workflow with no error diagnostics), `WorkflowError` (a file that can't be read or written). _Avoid:_ recipe, playbook, pipeline.

**Script**
A phase's plan written as code instead of a graph (M2), its calls replayed from the log. Its language is settled by a spike.
Code: `driver = "script"`.

**Driver**
What decides a phase's next run: a `session` (one agent conversation, no graph), a `workflow` (a graph) or a `script`. Later topologies (teams, the orchestrator, A2A) plug in here or as capabilities, never forced through a graph.
Code: `Driver::{Session, Workflow}`. _Avoid:_ runner, conductor, plan (that's the Plan view).

**Workflow id**
The stable name that says "this is the same workflow" across edits: the file stem, so `feature.toml` is `feature`. The `name =` field is a display label only, so rewording it never splits History.
Code: `WorkflowId`. _Avoid:_ workflow name (for the id), slug.

**Workflow fingerprint**
Computed from a workflow's steps, edges and settings, not its canvas layout, or from a script's content. It changes whenever behaviour changes, so every phase records exactly which form it ran. A workflow edited and changed back gets its old fingerprint again.
Code: `WorkflowFingerprint`. _Avoid:_ workflow version, workflow hash, revision, digest.

**Step**
One unit of work in a workflow, with a kind, a label and its own settings. Entering a step spawns a run.
Code: `Step`, `StepId`. _Avoid:_ node (except on the editor canvas), stage, task, job.

**Step kind**
What a step does:

- **Agent step** (`agent`): a harness works on the workdir from a skill or a prompt and writes its own handoff. Its outcome is `success` unless the agent reports `fail`.
- **Shell step** (`shell`): Patchbay runs a shell command in the workdir. Exit 0 is success, anything else is fail.
- **Route step** (`route`): sends the patch down one of several paths. An agent reports one of the step's custom outcomes; one outside them makes the handoff invalid.
- **Fan-out step** (`fanout`): runs several lanes at once, each in its own workdir, and joins them: a pick for takes, a merge for parts.

Code: `StepKind`; each kind's settings are `AgentStep`, `ShellStep`, `RouteStep`, `FanoutStep`. _Avoid:_ node kind; the kinds human, command, branch, switch, join; review, pick and merge as step kinds.

**`prompt`**
What a step asks of whoever does it: the agent's prompt for an agent step, the text shown to the reviewer for a review.
_Avoid:_ check, look_for.

**Skill**
What an agent step runs: a `SKILL.md`, from the repo (`project:`, `.claude/skills/<name>/` for Claude Code) or the person's skill library (`library:`), shared with plain use of the harness. One that keeps to the shared frontmatter runs in Claude Code and Codex alike (Agent Skills). A step names a skill, a prompt, both (the prompt is the skill's arguments) or neither. A step writes it `<source>:<name>`; a bare name does not load. The name follows the Agent Skills rule: lowercase letters, digits and single `-`, at most 64.
Code: `skill = "project:plan"`, `SkillRef`, `SkillSource`, `SkillName`. _Avoid:_ recipe, template, playbook.

**Skill library**
The person's own skills, in `~/.patchbay/skills/`, shared across projects and harnesses; a step calls one as `library:<name>`.
Code: `SkillSource::Library`. _Avoid:_ skill store, marketplace.

**`command`**
The shell command a shell step or a service runs.
_Avoid:_ run, cmd, exec.

**Drafted workflow**
A workflow written for one issue, when no repo workflow fits its shape: `.work/pick/issue-<n>.toml`, which `/pick` writes and `patchbay start` takes by path. It keeps the **floor**, checked by `cargo xtask check-draft`: every path to the pull request passes `just gate` and then a **reviewer** (a route step copied from a repo workflow), and it brings no shell command of its own.
Code: `check_draft`. _Avoid:_ custom workflow, generated workflow; review step for the reviewer.

**Review**
A setting on any step: its run isn't done until a person, or a judge, approves it on the **review page** (the handoffs, a diff per run, the checks' results). **Approve** finishes the run with its own outcome. **Changes** continues the same run with the comments as its next message, up to `rounds` when set (then it ends with `changes`), until approved when not; **Changes fresh** starts the step over in a new run with the comments as its note. `scope` is the run's diff or the whole phase's.
Code: `review = { by, rounds, scope }`, `Review`, `ReviewAnswer::{Approve, Changes { fresh }}`, `ReviewRequested`. _Avoid:_ review step, gate.

**Line comment**
What a person writes on one line of a diff on the review page: the new side's line, or the old side's for a removed one. Comments are **pending** until one answer sends them all, each under its `path:line`, with the overall text last: a review's Changes, or the text of a phase end's Continue, Rerun, Go to step or Follow up. The daemon stores only that message. _Avoid:_ annotation, note (the overall text, or a rerun's), thread, suggestion.

**Service**
A process a workflow keeps running for the length of a phase, such as a dev server for tests, with a readiness check.
Code: `[[service]]`, `Service`. _Avoid:_ daemon, sidecar.

**Output**
A file a step produces and declares, such as a report. The patch lists its outputs.
Code: `outputs = ["report.md"]`. _Avoid:_ artifact (A2A's word for a remote agent's output).

**Edge**
A connection from one step to another, taken when the step it leaves ends with a matching outcome (`on`).
An edge's `session` is `fresh` (the default: the next run starts a new conversation) or `continue` (the next run resumes the session of that step's latest run, with the handoff that sent it back as its message).
Code: `Edge`, `EdgeId`, `[[edge]]`, `session = "continue"` (`EdgeSession`); `EdgeTaken` when a patch follows one. _Avoid:_ wire, link, connection, transition.

**Outcome**
The named result a run ends with; it picks the edge to take next: `success`, `fail`, `changes` (from a review), or a custom outcome. An agent step's is `success` unless the agent reports `fail`; a route step's agent must report one. Spelled in lowercase letters, digits, `-` and `_`, at most 63 characters, the same in workflow, prompt, events and report files.
Code: `Outcome`. _Avoid:_ result, exit, status, decision; `discard` and `approve` (close ends a patch; approving keeps the step's own outcome).

**Report**
How an agent tells Patchbay its run's outcome: the MCP `report` tool from Patchbay's plugin, or `patchbay report --outcome success`. Required only on a route step.
Code: `Report`, `run.report`.

**Custom outcome**
An outcome a route step defines itself. A route step `size` might end `small` or `large`, and each edge leaving it says `on = "small"` or `on = "large"`.
Code: `Outcome::Custom(CustomOutcome)`. _Avoid:_ case.

**Default outcome**
The outcome an edge routes on when it names none: `success` for agent, shell and fan-out steps; none for route steps.
Code: `StepKind::default_outcome()`.

**Loop**
A path back to an earlier step. Each pass spawns a new run of that step.
_Avoid:_ rerun (Rerun is an action), cycle.

**Run cap**
How many runs a step may have in one phase: `max_runs`, 3 by default. Entering it once more opens a `next` ask with `cap`. Only a person goes past it.
Code: `max_runs = 3`. _Avoid:_ loop cap, loop limit, max, max_loops.

**Start step**
The step a phase enters first. Code: `start = "plan"`.

**End**
Any outcome with no edge: the phase ends there with that outcome. A `success` end finishes the phase (the patch shows `finished`, nothing joins the queue); any other opens a `next` ask. A step with no edges out is an end on every outcome. Validation notes an end on a step that has other edges (info `UnroutedOutcome`) and never rejects it.
_Avoid:_ end step (any step can be one), exit, terminal step.

**Layout**
Where steps sit on the editor canvas. Not part of the workflow fingerprint. Code: `[layout]`, `Layout`.

**Diagnostic**
One result of validating a workflow, with a severity: error, warning or info. The editor lists them.
Code: `Diagnostic`, `Severity`, `DiagnosticId` (the rule it comes from). _Avoid:_ check, finding.

**Check**
A pass/fail result of a tool such as a typecheck or lint, reported in a handoff, as in GitHub checks.
_Avoid:_ using it for validation results or reviewer instructions.

## Patches and execution

**Patch**
One brief carried through one or more phases in its own workdir: a proposed change. The central thing Patchbay runs and shows. It ends when someone closes it. A `.patch` diff file is a different thing.
Code: `Patch` (also the decider aggregate, with `PatchState`, `PatchCommand`, `PatchEvent`, `PatchWant`, `PatchError`), `PatchId`, `PatchName`, `PatchSummary` (a row of the Patches list). _Avoid:_ track, job, task, run, ticket.

**Brief**
The GitHub issue or note that describes the work a patch does. Briefs not yet started wait in the Plan inbox.
Code: `Brief`. _Avoid:_ source, inbox item, ticket, spec.

**Patch name**
A patch's short readable name, e.g. `rate-limit`, used in its branch `pb/rate-limit` and its workdir path.
Code: `PatchName`. _Avoid:_ slug, track slug.

**Phase**
One driver carried out on a patch: a session, or a workflow pinned to its fingerprint. A patch's first phase starts from its brief; each later one starts from the last handoff, after a Follow up. Run numbers and run caps count per phase, and a patch can have the same workflow in more than one phase.
Code: `Phase`, `PhaseNumber` (`p1`, from 1), `PhaseStarted`, `PhaseEnded`, `Origin` (`Brief`, or `Handoff{run}`: the patch's newest valid handoff, which run left it), `input` (a Follow up's text, its first run's first message), `max_phases` (how many phases of one workflow a patch may have before only a person follows up into it; 1 by default, and 10 phases per patch in all). _Avoid:_ sweep, leg, chapter, act, shift, pass, stage, workflow run.

**Event**
Something that happened, stored in a patch's log: an input recorded, or a decision such as an edge taken. Never an effect: what must happen next is a want.
Code: `PatchEvent`, with `type` and `v` on every stored event. _Avoid:_ fact, effect event.

**Want**
Something the core says must be true now: a workdir, a live terminal for a run, an open ask, a message delivered, a wake-up. The daemon makes it true. Computed from the state, never stored. A code word.
Code: `wants(state)`, `PatchWant`; `WantKind` names one without its data, as in the `failed(workdir)` why. _Avoid:_ effect event, intent, need.

**Decision point**
Where a patch waits to be told what next: an ask of kind `next`, with a `why` (`ended(outcome)`, `cap`, `exited`, `limit`, `no report`, `failed(effect)`, `reopened`). Every action is legal on every one, and Patchbay suggests none: the agent writes its own suggestions in its handoff. The person replies in words and picks an action: Continue, Rerun, Go to step, Follow up or Close.
Code: `AskKind::Next`, `Why`, `Action`. _Avoid:_ checkpoint, gate, halt, suggestion.

**Continue / Rerun / Go to step / Follow up / Close**
The five actions on a decision point. **Continue** (the default) sends the text to the step's last session: an exited run goes on as the same run, a done run gets a new run of its step on that same session, and a shell step runs again. On a finished phase Continue needs no ask: it is the next message. **Rerun** spawns a new run of the step in a fresh session, with the text as its note, optionally from the restore point where the step last started. **Go to step** picks the next step by hand, edge or not, with the text as the new run's note; its answer is the record, not an edge taken. **Follow up** ends the phase and starts another driver from the last handoff: a fresh session with a prompt, or a workflow. **Close** ends the patch. The first three stay in the phase; Follow up and Close leave it.
Code: `Action::{Continue, Rerun, GoToStep, FollowUp, Close}`, and `ActionTaken`, what `Answered` records of it (a Follow up's workflow by id); `Continuation` is how a run's next terminal continues its session, the `continuation` field of a run want. _Avoid:_ resume, retry and set outcome as actions, instruct and phase as actions, cancel, remove.

**Ship**
The repo's workflow for turning a patch's work into its ending: a PR, a commit, files. A decision point offers it as a Follow up.
Code: `ship = "pr"` in `.patchbay/config.toml`. _Avoid:_ deliver, publish (for a patch).

**Orchestrator**
A long-lived agent that can answer asks in a person's place, from the ask, the handoffs and the log. It is an RPC client, like the app; its answers are events, like a person's, and it never goes past a run cap.
Code: `by = "orchestrator"`. _Avoid:_ supervisor, manager, root agent.

**Conductor**
The harness session every patch has for its whole life, across phases: the patch page's first tab, the chat the person talks to (D53). On a session phase it does the work, and each turn sent to it is a run on its session; on a workflow phase it directs and step runs do the editing. It acts like the person only when the person or its first message asks: it reads through Patchbay's MCP tools, can answer asks, Continue, Rerun, Go to step, Interrupt and start a phase on its own patch only, and can start new patches. Unlike the orchestrator it has no autonomy of its own. Configured by a workflow's `[conductor]` table.
Code: `TerminalKind::Conductor`, `by = "conductor"` (`By::Conductor`), `[conductor]`. _Avoid:_ assistant, copilot, chat agent, main agent, orchestrator (that one answers on its own).

**Parent patch**
The patch whose Conductor started a patch. A patch has at most one, fixed when it opens, and a patch with a parent can't start patches (D53).
Code: `parent` in `PatchOpened`, `PatchState::parent`. _Avoid:_ child session, sub-patch, spawner.

**Main Conductor**
The one harness session per daemon that belongs to no patch (D56): the chat for starting patches, seeing open asks and acting on any patch, only when the person asks. It edits nothing; the work happens in patches, each with its own Conductor. "Conductor" alone means a patch's, except in the app's patch list, where the **Conductor** row pinned above every patch is this one.
Code: `by = "main-conductor"` (`By::MainConductor`), `conductor.open`, `conductor.close`, `ConductorClosed`, its events in `daemon.jsonl`. _Avoid:_ global conductor, root conductor, dispatcher, orchestrator (that one answers on its own).

**Milestone note**
A short line the daemon tells the Conductor when a step starts, a step finishes (with its outcome and handoff), an ask opens or a phase ends. A hook of the Conductor's `claude` waits for them and wakes it: nothing is typed, and those that came together arrive together. A workflow's `[conductor]` table picks which it gets. After one wakes it, or after it is reopened on its session, the Conductor can't act on the patch until the person types, unless the patch's first workflow gave it a prompt or skill. A parent patch's Conductor also gets a note when a child opens an ask or becomes finished: its `milestones` don't filter it, and it holds the Conductor until the person types, even with a prompt or skill, and also once reopened.
Code: `milestones` in `[conductor]`, `patchbay hook wake`. _Avoid:_ notification (that is the macOS one), event (that is the log's), ping.

**Patch title**
The patch's display title, 3–6 words, set by the Conductor through a tool or by the person; until there is one, the brief's first line stands in. A title the person set is never overwritten. The patch name stays the handle for the branch and the CLI.
Code: `PatchTitled{title, by}`. _Avoid:_ label, name (that is the patch name), subject.

**Patch status**
Where a patch stands, as its badge in the Patches view shows, computed from its wants: `running`, `finished` (its phase ended with `success`; open, nothing asked), `needs-you`, `waiting` (on a wake-up, a limit or the orchestrator), `closed`. Only patches have a status; a run has a state.
Code: `PatchStatus`. _Avoid:_ work state, state, track status; `done` and `failed` for an open patch.

**Stuck**
A patch whose carry loop ended with an error (a failed cleanup, a rejected command); it stays listed with the error instead of vanishing, and `patch.resume` retries it. Also a patch whose Conductor hasn't reached its session in time, as on a login or trust screen: the patch carries on and the Conductor stays open for the person to answer, which clears it. Shown next to the status, not a status of its own.
Code: `Stuck`, `PatchSummary::stuck`. _Avoid:_ crashed, broken, failed (a run fails).

**`needs-you`**
The patch can't continue until a person answers an ask.
Code: `PatchStatus::NeedsYou`. _Avoid:_ waiting, attention, blocked.

**Run**
One execution of one step, or of a spawned agent, in a phase. It is pending, live, exited or done, and can span several terminals. Live, the harness reports it working or waiting. Entering a step again spawns run 2, 3… Patches are started, not run.
Code: `Run`, `RunNumber` (starts at 1), `RunKey` (a path such as `p1/impl#2`, one `RunSegment` per level), `RunState`, `RunPhase` (its public mirror), `CurrentRun`; `RunSpawned`, `RunExited`, `RunDone`. _Avoid:_ attempt, iteration, execution, RunNo.

**Exited**
A run whose process ended before it was done: a crash, a closed daemon, a limit the harness won't wait out. Continue starts it again on its session, from its own workdir.
Code: `RunState::Exited`, `RunExited`. _Avoid:_ stopped, lost, halted, killed, aborted.

**Interrupt**
The harness's own way to stop an agent's turn: Esc in Claude Code (SIGINT to a headless run, which ends its process), `turn/interrupt` in Codex, `session/cancel` in ACP. An interactive run stays live and waits in its session for the next message.
Code: `patch.interrupt`, `Interrupted`. _Avoid:_ stop, pause, cancel (for a turn).

**Pause**
A person stops an open patch from doing anything for now. A paused patch wants only its open asks: no workdir, run, restore or cleanup, and Patchbay answers nothing on it. A person can still answer, and what the answer starts waits for Resume; the main Conductor can only close it or resume it. Resume brings back exactly the wants it had; closing ends the pause. Killing a live run's process is the daemon's job.
Code: `PatchCommand::{Pause, Resume}`, `PatchPaused`, `PatchResumed`, `PatchStatus::Paused`, `patch.pause`, `patch.resume`. _Avoid:_ stop, halt, suspend, park (for a patch).

**Done**
A run that is finished for good, with its outcome and its handoff. A done run never runs again: Continue on it spawns a new run on the same session.
Code: `RunState::Done`, `RunDone`. _Avoid:_ completed, abandoned.

**Close**
End a patch: `done` or `dropped`, keeping or deleting its workdir. Deleting removes the workdir at once, asking first when it holds unfinished work, and is final: a patch closed with `delete` can't be reopened. A patch closed with `keep` can be reopened; it comes back at a `next` ask, why `reopened`, in the phase it closed in. After 3 automatic reopens, only a person reopens it. A finished patch whose branch has landed in the default branch (a fast-forward, a merge commit, a squash or a rebase) closes itself `done` and `delete`, by Patchbay, because it landed, and is forgotten. Every other close is asked for, by a person, a tool or a rule. A kept workdir can be deleted later with a close `delete`.
Code: `PatchClosed{resolution, cleanup, by, reason}`, `Resolution`, `Cleanup`, `CloseReason` (`asked`, `landed`) (also the want to remove the workdir), `WorkdirRemoved`, `PatchReopened`, `Reopen`, `patch.close`, `patch.reopen`. _Avoid:_ discard, cancel, remove, abandon, completed.

**Forget**
Remove a closed patch whose workdir is gone: its log, its recordings and its restore points. A patch that landed is forgotten at once; any other closed patch on command. Final, and the patch is no longer listed, even by `status --all`.
Code: `patch.forget`, `patchbay forget`. _Avoid:_ delete (that is the workdir), purge, archive.

**Restore point**
A commit of a workdir at a run boundary, untracked files included, under a private ref in its own repo; no branch moves. The review page diffs a run's two; Rerun can go back to where its step last started.
Code: `RestorePoints`, `RestoreRepo`, `RestorePointName`, `RunBoundary`, `refs/patchbay/<patch>/<run>/start`, `/end` and `/replaced`. _Avoid:_ checkpoint, snapshot (insta's), ghost commit.

**Terminal**
A process in a PTY, recorded byte for byte: a run's (an agent CLI or a shell command), or a patch terminal. It is what people watch and type into. A run can have several, one after another.
Code: `Terminal`, `TerminalId`, `TerminalHost`; `TerminalKind` (`Agent` for agent and route steps, `Shell` for shell steps, services and shell tabs, `Conductor` for the Conductor's). _Avoid:_ session (Claude Code's word for a conversation), process, PTY.

**Patch terminal**
A terminal that belongs to the patch, not to a run: the Conductor's, or a shell tab (D54). It has no run key, no restore points and no handoff, no handoff gate ends it, and run caps don't count it. Closing the patch kills it.
Code: `TerminalOpened{terminal, kind, session?}`, `TerminalClosed{terminal}`. _Avoid:_ run terminal, background terminal.

**Shell tab**
A plain `$SHELL` in the patch's workdir, on its branch, that the person opens with `+` or ⌘T beside the Conductor. The daemon spawns it over RPC, never the app; it lives until its tab or the patch closes, and outlives an app quit. There are no agent tabs.
Code: `terminal.open {patch, kind: shell}`, `terminal.close`, `TerminalKind::Shell`. _Avoid:_ console, scratch terminal, agent tab.

**Preview tab**
The one tab, in italics at the end of the patch page's tab bar, that shows a run that is over, opened from the Runs list. The next one opened replaces it; its × or ⌘W closes it, unless it is the only tab. A live run has a run tab instead, which takes the preview's place if the run goes live again.
Code: `TabKind::Preview`. _Avoid:_ temporary tab, peek, ended tab.

**Handoff tab**
A tab of the window's own patch page that shows one handoff as markdown, when the Handoffs widget is set to open them in a tab. It has no terminal. One handoff is open at a time: the next one opened takes its place, and the tab's × or ⌘W closes it.
Code: `TabKind::Handoff`. _Avoid:_ report tab, document tab.

**Session**
A harness's own conversation, which Continue resumes; a fork only for fan-out. As a driver, a phase that is one conversation and no graph. Bound to a run with its harness, version and directory.
Code: `SessionBound`, `SessionId`, `SessionStarted`. _Avoid:_ session for a terminal.

**Handoff**
The markdown a run leaves for the next step. Agents write their own; Patchbay writes the rest. Steps share handoffs; an edge with `session = "continue"` shares a conversation too.
Code: `Handoff`. _Avoid:_ summary, report, notes, context.

**Handoff section**
A required `##` heading in a handoff. A handoff is valid when every required section exists and isn't empty, and a route step reported its outcome. Code: `handoff.required`, `HandoffSpec`.

**Handoff gate**
A run isn't done until its handoff is valid. For Claude Code it blocks the Stop hook, at most twice per run (D23); after that a `next` ask opens with `no report`.
Code: `TurnEnded`, `StopBlocked`, `MAX_BLOCKS`. _Avoid:_ stop gate.

## Topologies

**Spawn**
Start a child run, in a shared or an isolated workdir. Entering a step is a spawn; an agent step given the `spawn` capability can spawn runs itself.
Code: `RunSpawned{key, parent, spec, by}` (`SpawnedBy`), `run.spawn`, `can = ["spawn"]`. _Avoid:_ fork, launch.

**Message**
Something one run sends another while both are live, delivered through the harness. A capability an agent step can be given.
Code: `MessageSent`, `Deliver`, `run.send`, `can = ["message"]`. _Avoid:_ mail, signal.

**Worker / operator / observer**
The three kinds of caller. A worker is a run, calling with its run token, and can only act on its own run. An operator is a person's client: the app, the CLI, or Claude Code through `patchbay mcp`. An observer only reads: patches, asks and History, for a shared feed or a dashboard.
Code: `initialize {token}`, `PATCHBAY_TOKEN`. _Avoid:_ agent and user for the scopes.

## Fan-out

**Lane**
One parallel line of work inside a fan-out, with its own workdir, harness and model: `lanes = [{ harness = "codex", model = "gpt-5.3" }, …]`.
Code: `Lane`, `LaneId`, `LaneSpec` (a lane's harness and model, also a judge's). _Avoid:_ lane for anything else (see Workstream and Row), worker, fork.

**Join**
How a fan-out step ends: a pick for takes, a merge for parts.
Code: `join = { pick = … }` or `join = { merge = … }`, `Join`.

**Takes mode / take**
Every lane does the same work with a different agent. Each lane's result is a take, and the join picks one.
Code: `mode = "takes"` (`FanoutMode`), `TakePicked`.

**Parts mode / part**
The work is divided across lanes, one part per lane, and the join merges the parts. A clash while merging is a **merge conflict**.
The lanes come from a handoff section (`lanes_from = { step, section }`, `LanesFrom`) or a `count`. The join merges by `git` or `handoffs` (`MergeBy`) and on a merge conflict asks or lets an agent resolve it (`on_conflict`, `OnConflict`).
Code: `mode = "parts"`, `Part`, `PartsMerged`, `MergeConflict`. _Avoid:_ split mode.

**Judge**
An agent that compares work against criteria: picks a take, or reviews a step.
Code: `pick = "judge"`, `review = { by = "judge" }`, `judge = { harness = "claude-code", model = "opus" }`, `criteria`.

**Lane failure**
What a fan-out does when one lane fails: keep the others going (`continue`) or run the lane once more (`retry_once`).
Code: `on_lane_fail`, `OnLaneFail`.

## Asks and autonomy

**Ask**
Something a patch needs answered, raised in the one queue. A question carries the agent's choices; a `next` ask takes an action.
Code: `Ask`, `AskId`, `AskOpened`. _Avoid:_ attention item, notification (that is the banner that points at an ask), alert, request, prompt.

**Ask queue**
Every open ask from every patch, in one list: the ⌘K layer over every view, and `patchbay asks` in the terminal.
Code: `ask.list`. _Avoid:_ attention queue, inbox.

**Home**
The app's view of the ask queue: the row pinned under the Conductor row, above every patch (with the open-ask count), or ⌘←. It picks no patch. The Asks widget lists every patch's asks, oldest first, unless its scope says otherwise.
Code: `GoHome`, `Store::queue(None)`. _Avoid:_ inbox, all patches, dashboard.

**Notification**
The macOS banner the daemon shows when an ask opens: the patch's name as its title, why the ask opened and its first line as its text. Only an ask as it opens shows one, never an ask read back from the log. On by default; `PATCHBAY_NOTIFY=1` turns it on and any other value off, and a daemon with its own `PATCHBAY_HOME` (every test's) shows none unless told to. Not an ask: it only points at one.
Code: `Notify`, `Osascript`, `Silent`. _Avoid:_ alert, toast, ask (for the banner).

**Ask kind**
Why an ask was raised.
Code: `AskKind`. _Avoid:_ attention kind.

- `next`: a decision point; the phase can't go on.
- `permission`: the harness asks to use a tool that the step's permission lists don't decide.
- `question`: an agent asks something, through the harness (`AskUserQuestion` in Claude Code).
- `review`: a reviewed step's run waits for approval.
- `pick`: a takes fan-out's join waits for a person to pick a take.
- `overlap`: two open patches changed the same file. An early warning, raised as soon as it happens; lanes never raise it.

**Answer**
What answers an ask: a choice, text, or both, and on a `next` ask an action, with who gave it (`by`) and through which client (`via`, `terminal` when the person typed into the run's terminal, `harness` when a `permission` or `question` ask closed because the harness gave up waiting: its hook timed out or was killed). Text alone on a `next` ask means Continue.
Code: `ask.answer {ask, choice?, text?, action?}`, `Answered`. _Avoid:_ resolve, respond.

**Autonomy**
How much an agent may do without asking for permission, chosen when a patch starts:

- `manual`: ask for every permission that no permission rule explicitly allows.
- `auto`: the harness's own auto mode decides what is safe (Claude Code's `auto`, Codex's Auto); Patchbay keeps no safe-rule list of its own.
- `bypass`: allow everything except what a permission rule explicitly denies. Nothing is asked.

Code: `Autonomy`. _Avoid:_ ask, guarded, safe and full as level names.

**Permission rule**
One rule that answers a permission on the person's behalf, with a **verdict**: `allow`, `ask` (raises an ask) or `deny`. A step's rules are written in the harness's own syntax and compiled into its per-run settings, so the harness applies them.
Code: `permissions = { allow = [...], ask = [...], deny = [...] }`, `Permissions`, `PermissionRule`, `Verdict`. _Avoid:_ autonomy rule, policy.

## App window

**Toolbar**
The strip across the top of the window, in the row of the traffic lights: New patch, the open patch's repo, title and branch, and Asks while no Asks widget is on screen (D55).
Code: `Toolbar`. _Avoid:_ title bar, header, status bar.

**Composer**
Where the person writes a new patch: repo, brief, driver and autonomy, with Start. It takes the patch page's place, and keeps its draft until the patch starts or the app quits.
Code: `Composer`. _Avoid:_ new-patch dialog, wizard, form.

**Dock**
The app window under its toolbar: the widgets, resized and dragged beside, under and into each other, saved as `layout.json` (D55).
Code: `Docked`, `DockArea`. _Avoid:_ workspace, pane grid.

**Widget**
One panel of the dock: Patches, the patch page, Asks or Handoffs. The layout holds instances of them, so a kind can show twice with its own scope and settings.
Code: `Widget`, `Kind`. _Avoid:_ plugin, view, tool window.

**Widget scope**
What a widget instance shows: it follows the selected patch, covers all patches (or one repo), or is pinned to one patch.
Code: `Scope`. _Avoid:_ filter, binding.

## Agents and harnesses

**Harness**
An agent CLI or remote agent Patchbay drives: Claude Code, Codex, an ACP agent, or an A2A agent, through an adapter.
Code: `Harness`, `HarnessId` (`claude-code`, `codex`, `acp:<name>`, `a2a:<name>`; the name is an `AcpName`). _Avoid:_ provider, backend, agent type.

**Agent**
A harness with a model and effort, at work in a terminal for an agent step, a lane, a judge or a spawned run.
_Avoid:_ bot, assistant.

**`harness` / `model` / `effort`**
The fields that name an agent: which harness, which model it runs, how hard it thinks (`low`, `medium`, `high`; `Effort`).
_Avoid:_ `agent =` for the harness field, `"harness:model"` strings.

**Hook**
An event a harness reports to Patchbay while it runs, through `patchbay hook <event>`. Some of Patchbay's hooks hold the agent until the queue answers (a permission, a question). Hooks from the user's own Claude settings are **user hooks**; they still run.

**Plugin**
The harness's word, kept: the bundle Patchbay passes to each run of a harness (`--plugin-dir` for Claude Code), carrying its hooks, its MCP server (`report`, earlier handoffs) and its skills. Never written into the user's own config.
Code: `--plugin-dir`. _Avoid:_ plugin for a device (that's a device package), extension, add-on.

## Repos and workdirs

**Repo**
A git repository registered with Patchbay, holding its workflows in `.patchbay/`.
Code: `Repo`, `RepoId`, `repo.open`. _Avoid:_ workspace (that's Cargo's), project.

**Workdir**
The folder a patch works in, from a provider: `worktree` (a git worktree, the default in a repo), `copy` (an APFS clone) or `dir` (a new folder, or an existing one used in place). Its path never changes while the patch is open. Patchbay runs no environment for it: a repo that needs one sets it up in its workflow's first step. The first run starts once it is ready.
Code: `Workdir`, `WorkdirProvider`, `WorkdirSpec` (the provider a patch opens with). _Avoid:_ workspace, sandbox, checkout.

**Worktree**
A git worktree: the `worktree` workdir provider, and each lane's workdir in a repo.
Code: `Git` (the port that creates them), `GitCli`, `FakeGit`. _Avoid:_ worktree for any workdir.

**Base**
The commit a worktree's branch was at when the worktree was created: the repo's HEAD for a new branch, the branch's own tip for one taken over (`reuse_branch`).
Code: `Worktree::base`, a `CommitSha`. _Avoid:_ parent, origin.

**Set-aside workdir**
A finished patch's worktree that Patchbay kept for another branch: HEAD detached, no changes, and nothing untracked or ignored but the paths the repo names to keep, such as its build output. Setting it aside refuses uncommitted files and a lock; taking it writes only the files that differ, or every tracked file when a `.gitattributes` does.
Code: `Git::set_aside_worktree`, `Git::take_worktree`, `GitError::NotSetAside`. _Avoid:_ warm folder, free folder, pooled or parked worktree.

**Branch**
A git branch, and only that. Each patch in a worktree gets `pb/<patch-name>`.
Code: `Branch`.

## Accounts and limits

**Account**
One signed-in harness plan whose usage counts against limits.
Code: `Account`. _Avoid:_ user, profile.

**Limit window**
A usage allowance that resets on a schedule, e.g. five-hour or seven-day. One measurement of it is a **limit reading** (used, resets at, source, age); running out is **limit reached**.
Code: `LimitWindow`, `LimitReading`, `LimitReached`. _Avoid:_ quota, LimitHit.

## Devices

**Device**
A block in a step's chain that shapes or checks the step: Model, Context, Limits, Permissions, Handoff, Command, Review, or a device package. Its settings are **params**, each drawn as a **control** (knob, segmented, meter).
Code: `Device`, `[[param]]`, `control`; a step's devices are `devices.<name>` in its workflow (`Devices`). _Avoid:_ module, middleware.

**Chain**
A step's ordered devices.

**Device package**
A device someone else wrote: a manifest plus a script (v1) or a WASM component (v2). Code: `device.toml`. _Avoid:_ plugin (that's the harness's bundle).

## Recordings and history

**Recording**
Everything a terminal printed, saved as raw bytes with timestamps, so History can replay exactly what the screen showed.
Code: `<terminal>.pbrec`. _Avoid:_ record (the event log has records), log, cast (asciicast is only the export).

**Line**
One JSON-RPC 2.0 object on its own line of a connection: a request, a response, an error or a notification. Code: `Line`, `to_line`, `from_line`. _Avoid:_ message (that is a run-to-run **Message**), packet, envelope.

**Topic**
What a client subscribes to: `patches`, `asks`, `patch:<id>` or `terminal:<id>`. The daemon sends a topic's snapshot first, then its changes. The snapshot topics (`patches`, `asks`, `patch:<id>`) are latest-wins: a slow client finds only the newest snapshot pending. Code: `Topic`. _Avoid:_ channel, feed.

**Frame**
One timestamped chunk of output in a recording: `{seq, t, bytes}`. A recording is a list of frames. A frame may also say what it is beyond output, its **kind**: a **warning** about the run, or the **done frame**, the last of a run's recording, which tells how the run ended (cost, time, turns, tokens, exit or signal). Its bytes always hold the text shown, so a client that only prints still reads it.
Code: `Frame`, `FrameKind`, `RecordingLine` (a frame as a `.pbrec` line, with its `v`), `RunDoneSummary`. _Avoid:_ chunk, summary frame, result frame (`result` is Claude's line the done frame is made from).

**Keyframe**
A full copy of the terminal screen saved inside a recording every 60 s or 1 MB of output, so History can seek without replaying from the start, the way a video player does.
Code: `Keyframe`. _Avoid:_ snapshot (that's insta's).

**Timeline**
History's clock-time view: one **row** per patch or lane, a bar for each run, including time spent waiting on you.

## Product parts

**Patchbay.app**, **patchbayd**, **patchbay**
The macOS app, the daemon (one per user per machine; it owns every patch and terminal on that machine), and the CLI (which also carries the hook and statusline shims).

**Host**
A machine running `patchbayd`: the Mac itself, or a cloud or office machine reached remotely (D48). Its patches, workdirs and terminals live on it; clients are windows onto it, and the app can show several hosts at once.
Code: `patchbay proxy`. _Avoid:_ server, remote, box, node, machine (for a host).

**Final diff**
Everything a patch changes against its base, uncommitted and untracked files included. On a branch it took over, the commits already there are not its own and are left out.
Code: `patch.diff {base: true}`. _Avoid:_ total diff, patch diff.

**Views**
- **Plan**: where work is prepared, the inbox of briefs and the workflow editor.
- **Patches**: the main screen, the patches as a tree, repo → patch, each row with its state, where it lives and what runs or waits now. Open a patch for its terminals, the step view and the review.
- **History**: the person's prior (closed) patches, searchable, each opened read-only: the Conductor's transcript, the final diff, the handoffs. The timeline and replay come in M2.
- **Settings**: settings and first run.

_Avoid:_ Run view, Tracks view, pipeline, strip.

**Session pane**
The patch page's view of the picked tab's terminal (the Conductor's, a live run's or a shell tab's), or of the picked run's: its recording replayed, then live, taking typing while it has focus. An ended or headless run's pane is read-only, with a line under it saying why. It shows the run's session; the terminal is still a terminal.
Code: `SessionPane`, `TerminalCall`. _Avoid:_ session (for the terminal it shows), console, output view.

## Building Patchbay

Words for how Patchbay itself is built. They never appear in the product.

**Workstream**
One of the two parallel lines of work that build Patchbay, Engine and UI (D28), and the field of that name on the GitHub Projects board.
_Avoid:_ lane, stream.

**Decider**
The pure core of an aggregate (Patch, Account): `decide` turns a command into events or rejects it, `evolve` folds an event into state, `wants` says what must be true now (D11). It never performs I/O; time and IDs arrive in commands.
Code: `Decider`. _Avoid:_ state machine, reducer, handler.

## Retired words

Never use these for Patchbay concepts: track, job, session (for a terminal), workspace (for a repo or a workdir), attention item, node kind, work state, edge `max`, loop limit, loop cap, `loop_cap`, loop edge, stop gate, human / command / branch / switch / join / review / pick / merge steps, case, inbox item, agent spec, `gate`, `stalled`, `failure`, `collision`, `guarded`, `safe`, wire, strip, pipeline, `discard`, cancel and remove (for closing a patch), completed (for a patch), halted, `approve` (as an outcome), instruct (as an answer or a workflow), sweep, leg, chapter, act (for a phase), stopped, stop cause, stopping, resteer, stop and hand off, take-over, hand back, driving, Resume, Retry and Set outcome (as answers), suggestion, prefill, answer policy, steering, auto-safe, budget, escalated, `idle` and `timeout` (as asks), shadow repo, plugin (for a device).
