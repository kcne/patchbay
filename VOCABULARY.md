# Patchbay vocabulary

The names Patchbay uses for its own concepts, in code, UI, protocol, docs and issues. One concept, one word: when anything in the repo or on GitHub says it differently, this file wins and the other place gets fixed.

Each entry says what the thing is, then its names in code, and the words to avoid for it. To add or change a term, edit this file in the same PR as the code that needs it.

## Workflows

**Workflow**
A graph of steps joined by edges, stored as TOML in `.patchbay/workflows/`. A recipe; it never runs by itself. One workflow carried out on a patch is a sweep.
Code: `Workflow`, `ValidWorkflow` (a workflow with no error diagnostics), `WorkflowError` (a file that can't be read or written). _Avoid:_ recipe, playbook, pipeline.

**Workflow id**
The stable name that says "this is the same workflow" across edits: the file stem, so `feature.toml` is `feature`. The `name =` field is a display label only, so rewording it never splits History.
Code: `WorkflowId`. _Avoid:_ workflow name (for the id), slug.

**Workflow fingerprint**
Computed from a workflow's steps, edges and settings, not its canvas layout. It changes whenever the workflow's behaviour changes, so every patch records exactly which form of the workflow it ran. A workflow edited and changed back gets its old fingerprint again.
Code: `WorkflowFingerprint`. _Avoid:_ workflow version, workflow hash, revision, digest.

**Step**
One unit of work in a workflow, with a kind, a label and its own settings. Executing a step creates a run.
Code: `Step`, `StepId`. _Avoid:_ node (except on the editor canvas), stage, task, job.

**Step kind**
What a step does:

- **Agent step** (`agent`): a harness works on the worktree from a prompt and writes its own handoff, with its outcome.
- **Shell step** (`shell`): Patchbay runs a shell command in the worktree. Exit 0 is success, anything else is fail.
- **Review step** (`review`): waits for a person to look at the work and approve or ask for changes; they can also cancel or remove the patch. Raises a review ask.
- **Route step** (`route`): sends the patch down one of several paths. An agent picks one of the step's custom outcomes and writes it as its handoff's outcome; it is checked against them (one retry, then a halted ask).
- **Fan-out step** (`fanout`): starts several lanes at once, each in its own worktree. A pick step or a merge step closes it.
- **Pick step** (`pick`): waits for a takes fan-out's lanes, then a person or a judge picks one take.
- **Merge step** (`merge`): waits for a parts fan-out's lanes, then merges the parts, by git or by handoffs.

Code: `StepKind`; each kind's settings are `AgentStep`, `ShellStep`, `ReviewStep`, `RouteStep`, `FanoutStep`, `PickStep`, `MergeStep`. _Avoid:_ node kind; the kinds human, command, branch, switch, join.

**`prompt`**
What a step asks of whoever does it: the agent's prompt for an agent step, the text shown to the reviewer for a review step.
_Avoid:_ check, look_for.

**`command`**
The shell command a shell step runs.
_Avoid:_ run, cmd, exec.

**Edge**
A connection from one step to another, taken when the step it leaves ends with a matching outcome (`on`).
Code: `Edge`, `EdgeId`, `[[edge]]`; `EdgeTaken` when a patch follows one. _Avoid:_ wire, link, connection, transition.

**Outcome**
The named result a run ends with; it picks the edge to take next: `success`, `fail`, `approve`, `changes`, or a custom outcome. An agent writes its own in its handoff (`Outcome: success`).
Code: `Outcome`. _Avoid:_ result, exit, status, decision; `discard` (cancel and remove close a patch, they don't route it).

**Custom outcome**
An outcome a route step defines itself. A route step `size` might end `small` or `large`, and each edge leaving it says `on = "small"` or `on = "large"`.
Code: `Outcome::Custom(CustomOutcome)`. _Avoid:_ case.

**Default outcome**
The outcome an edge routes on when it names none: `success` for agent, shell, fan-out, pick and merge steps; `approve` for review steps; none for route steps.
Code: `StepKind::default_outcome()`.

**Loop**
A path back to an earlier step through a loop edge. Each pass creates a new run.
_Avoid:_ retry (a retry repeats the same run; a loop starts a new one), cycle.

**Loop edge**
The edge that closes a loop, found by a DFS from the start step that follows each step's default outcome first and `fail` last. Every loop edge needs a loop cap.
_Avoid:_ back edge.

**Loop cap**
How many times a loop edge may be taken in one sweep. Taking it once more halts the patch and raises a halted ask.
Code: `loop_cap = 3`, `LoopCapReached`. _Avoid:_ max, max_loops, loop limit.

**Start step**
The step a sweep enters first. Code: `start = "plan"`.

**End**
Any outcome with no edge: the sweep ends there with that outcome, and the patch is at a decision point. A step with no edges out is an end on every outcome. Validation notes an end on a step that has other edges (info `UnroutedOutcome`) and never rejects it.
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
One brief carried through one or more sweeps in its own worktree and branch, ending in a PR: a proposed change to the code. The central thing Patchbay runs and shows. It ends only when a person closes it: merged, cancelled or removed. A `.patch` diff file is a different thing.
Code: `Patch` (also the decider aggregate, with `PatchState`, `PatchCommand`, `PatchEvent`, `PatchError`), `PatchId`. _Avoid:_ track, job, task, run, ticket.

**Brief**
The GitHub issue or note that describes the work a patch does. Briefs not yet started wait in the Plan inbox.
Code: `Brief`. _Avoid:_ source, inbox item, ticket, spec.

**Patch name**
A patch's short readable name, e.g. `rate-limit`, used in its branch `pb/rate-limit` and its worktree path.
Code: `PatchName`. _Avoid:_ slug, track slug.

**Sweep**
One workflow carried out on a patch, from its start step to an end, pinned to that workflow's fingerprint. A patch's first sweep starts from its brief; each later one starts from the last handoff, at a decision point. Run numbers and loop caps count per sweep, and the same workflow can sweep a patch more than once.
Code: `Sweep`, `SweepStarted`, `SweepEnded`. _Avoid:_ leg, chapter, act, shift, pass, stage, workflow run.

**Decision point**
Where a patch waits to be told what next, with a reason: its sweep **ended** on an outcome, it **halted**, or it was **stopped**. The answers: retry the step, instruct, continue anyway (after a loop cap), start a sweep with a workflow, resume or resteer (after a stop), open the PR, cancel, remove. Each reason suggests one: an ended `fail` suggests retry, an ended `changes` instruct with the review comments, an ended `success` the PR. A person or the orchestrator answers.
_Avoid:_ checkpoint, gate.

**Instruct**
Answer a decision point with a prompt: a sweep of one inline agent step that does what the prompt says, from the last handoff.
_Avoid:_ follow-up step, ad-hoc step.

**Orchestrator**
A long-lived agent that can answer asks and decision points in a person's place, from the ask, the handoffs and the log. Its answers are events, like a person's.
Code: `answered_by = "orchestrator"` (a person is `"human"`). _Avoid:_ supervisor, manager, root agent.

**Patch status**
Where a patch stands, as its badge in the Patches view shows: `queued`, `running`, `needs-you`, `paused`, `failed`, `done`. Only patches have a status; a run is in progress or finished with an outcome.
Code: `PatchStatus`. _Avoid:_ work state, state, track status.

**`needs-you`**
The patch can't continue until a person answers an ask.
Code: `PatchStatus::NeedsYou`. _Avoid:_ waiting, attention, blocked.

**Run**
One execution of one step in a sweep. Entering a step again through a loop creates run 2, 3… Resuming a stopped run continues the same run in a new terminal. Patches are started, not run.
Code: `Run`, `RunNumber` (starts at 1); `RunStarted`, `RunInterrupted`, `RunResumed`, `RunFinished`. _Avoid:_ attempt, iteration, execution, RunNo.

**Stop / resume**
A person stops a patch: its run is interrupted, neither success nor fail, so nothing routes. Resume continues the same run where it was: the same agent conversation, or a shell step's command again. A usage limit stops and resumes the same way.
Code: `PatchStopped`, `RunInterrupted`, `RunResumed`. _Avoid:_ kill, abort, halt (Patchbay halts; a person stops).

**Resteer**
Stop the running agent and give it a new prompt in the same run.
Code: `RunResteered`. _Avoid:_ redirect, nudge.

**Stop and hand off**
Stop the running agent and have it write its handoff; the sweep ends there, and a new one can start from that handoff.
Code: `patch.hand_off`. _Avoid:_ checkpoint.

**Cancel / remove**
A person closes a patch without merging it. Cancel keeps its worktree, branch and log to look at; remove also deletes the worktree and branch. The log stays in History either way.
Code: `PatchCancelled`, `PatchRemoved`. _Avoid:_ discard, delete, abandon.

**Halted**
A patch halts when something unexpected happens at runtime: a loop cap is reached, a run crashes, a route agent's outcome is outside its step's twice, or the handoff gate runs out. A `halted` ask says why, and answering it is a decision point. A missing edge never halts: it is an end.
Code: `PatchHalted`. _Avoid:_ stuck, failed, stopped (a person stops a patch).

**Sweep ended / patch closed**
A sweep ends at an end, with that run's outcome. A patch is closed only by a person: merged, cancelled or removed.
Code: `SweepEnded`, `PatchMerged`, `PatchCancelled`, `PatchRemoved`. _Avoid:_ completed, finished (for a patch).

**Terminal**
The process behind a run, an agent CLI or a shell command, in a PTY and recorded byte for byte. It is what people watch and take over. Review steps have none.
Code: `Terminal`, `TerminalId`, `TerminalHost`; `TerminalKind` (`Agent` for agent and route steps, `Shell` for shell steps). _Avoid:_ session (Claude Code's word for a conversation), process, PTY.

**Handoff**
The markdown a run leaves for the next step. Agents write their own; Patchbay writes the rest. Steps share handoffs, never a conversation.
Code: `Handoff`. _Avoid:_ summary, report, notes, context.

**Handoff section**
A required `##` heading in a handoff. A handoff is valid when every required section exists and isn't empty. Code: `handoff.required`, `HandoffSpec`.

**Handoff gate**
A run doesn't finish until its handoff is valid. For Claude Code it blocks the Stop hook, at most twice per run (D23); after that the run ends with **handoff missing** (`HandoffMissing`) and raises a halted ask.
_Avoid:_ stop gate.

**Take-over / hand back**
A person takes over a terminal, which pauses the agent. Handing back resumes it, and the commands they ran go into the next handoff. Whoever holds the keyboard is **driving**.
Code: `TookOver`, `HandedBack`.

## Fan-out

**Lane**
One parallel line of work inside a fan-out, with its own worktree, harness and model: `lanes = [{ harness = "codex", model = "gpt-5.3" }, …]`.
Code: `Lane`, `LaneId`, `LaneSpec` (a lane's harness and model, also a judge's). _Avoid:_ lane for anything else (see Workstream and Row), worker, fork.

**Takes mode / take**
Every lane does the same work with a different agent. Each lane's result is a take, and a pick step picks one.
Code: `mode = "takes"` (`FanoutMode`), `TakePicked`.

**Parts mode / part**
The work is divided across lanes, one part per lane, and a merge step merges the parts. A clash while merging is a **merge conflict**.
The lanes come from a handoff section (`lanes_from = { step, section }`, `LanesFrom`) or a `count`. The merge step merges by `git` or `handoffs` (`MergeBy`) and on a merge conflict asks or lets an agent resolve it (`on_conflict`, `OnConflict`).
Code: `mode = "parts"`, `Part`, `PartsMerged`, `MergeConflict`. _Avoid:_ split mode.

**Judge**
An agent that compares takes against criteria and picks one for a pick step.
Code: `picker = "judge"` (`Picker`; a person is `picker = "human"`), `judge = { harness = "claude-code", model = "opus" }`, `criteria`.

**Lane failure**
What a fan-out does when one lane fails: keep the others going (`continue`) or run the lane once more (`retry_once`).
Code: `on_lane_fail`, `OnLaneFail`.

## Asks and autonomy

**Ask**
Something only a person can answer, raised by a patch and answered from the one queue.
Code: `Ask`, `AskId`. _Avoid:_ attention item, notification, alert, request, prompt.

**Ask queue**
Every open ask from every patch, in one list: the ⌘K layer over every view.
Code: `ask.list`. _Avoid:_ attention queue, inbox.

**Ask kind**
Why an ask was raised.
Code: `AskKind`. _Avoid:_ attention kind.

- `permission`: an agent wants to use a tool that no permission rule decides.
- `question`: an agent asks the person something.
- `review`: a review step wants a decision: approve or changes, or cancel or remove the patch.
- `pick`: a pick step waits for a person to pick a take.
- `halted`: Patchbay halted the patch and needs a decision: loop cap reached, a route agent's outcome outside its step's, handoff missing, or a crashed run. (A person stopping a patch is `PatchStopped`, not this.)
- `overlap`: two open patches changed the same file. An early warning, raised as soon as it happens; lanes never raise it.
- `limit`: an account ran out of a limit window.
- `idle`: the agent sits at its prompt doing nothing.
- `timeout`: a run went past its step's time limit.

**Answer / action**
What a person does to an ask: an action (allow, deny, approve, pick…) with an optional payload.
Code: `ask.answer`, `AskAnswered`. _Avoid:_ resolve, respond.

**Autonomy**
How much a patch may do without asking, chosen when it starts:

- `manual`: ask for every permission that no permission rule explicitly allows.
- `auto`: manual plus a small built-in set of safe rules, like Codex's Auto mode and Claude Code's accept-edits mode. Reading anything, editing inside the patch's worktree and running the workflow's shell steps are allowed; network access, `git push` and anything outside the worktree are asked.
- `bypass`: allow everything except what a permission rule explicitly denies. Nothing is asked.

Code: `Autonomy`. _Avoid:_ ask, guarded, safe and full as level names.

**Permission rule**
One rule that answers a permission on the person's behalf, with a **verdict**: `allow`, `ask` (raises an ask) or `deny`.
Code: `PermissionRule`, `Verdict`. _Avoid:_ autonomy rule, policy.

## Agents and harnesses

**Harness**
An agent CLI Patchbay drives: Claude Code, Codex or an ACP agent, through an adapter.
Code: `Harness`, `HarnessId` (`claude-code`, `codex`, `acp:<name>`; the name is an `AcpName`). _Avoid:_ provider, backend, agent type.

**Agent**
A harness with a model and effort, at work in a terminal for an agent step, a lane or a judge.
_Avoid:_ bot, assistant.

**`harness` / `model` / `effort`**
The fields that name an agent: which harness, which model it runs, how hard it thinks (`low`, `medium`, `high`; `Effort`).
_Avoid:_ `agent =` for the harness field, `"harness:model"` strings.

**Hook**
An event a harness reports to Patchbay while it runs, through `patchbay hook <event>`. Hooks from the user's own Claude settings are **user hooks**; they still run.

## Repos and git

**Repo**
A git repository registered with Patchbay, holding its workflows in `.patchbay/`.
Code: `Repo`, `RepoId`, `repo.open`. _Avoid:_ workspace (that's Cargo's), project.

**Worktree**
A git worktree Patchbay creates per patch and per lane, under App Support.
Code: `Worktree`, `Git` (the port that creates them), `GitCli`, `FakeGit`. _Avoid:_ checkout, sandbox.

**Base**
The commit a worktree's branch started from: the repo's HEAD when the worktree was created.
Code: `Worktree::base`, a `CommitSha`. _Avoid:_ parent, origin.

**Branch**
A git branch, and only that. Each patch gets `pb/<patch-name>`.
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
A block in a step's chain that shapes or checks the step: Model, Context, Limits, Permissions, Handoff, Command, Review, or a plugin. Its settings are **params**, each drawn as a **control** (knob, segmented, meter).
Code: `Device`, `[[param]]`, `control`; a step's devices are `devices.<name>` in its workflow (`Devices`; the Permissions device is `Permissions`). _Avoid:_ module, middleware.

**Chain**
A step's ordered devices.

**Plugin**
A device someone else wrote: a manifest plus a script (v1) or a WASM component (v2). Code: `device.toml`.

## Recordings and history

**Recording**
Everything a terminal printed, saved as raw bytes with timestamps, so History can replay exactly what the screen showed.
Code: `<terminal>.pbrec`. _Avoid:_ record (the event log has records), log, cast (asciicast is only the export).

**Frame**
One timestamped chunk of output in a recording: `{seq, t, bytes}`. A recording is a list of frames.

**Keyframe**
A full copy of the terminal screen saved inside a recording every 60 s or 1 MB of output, so History can seek without replaying from the start, the way a video player does.
Code: `Keyframe`. _Avoid:_ snapshot (that's insta's).

**Timeline**
History's clock-time view: one **row** per patch or lane, a bar for each run, including time spent waiting on you.

## Product parts

**Patchbay.app**, **patchbayd**, **patchbay**
The macOS app, the daemon (one per user; it owns every patch and terminal), and the CLI (which also carries the hook and statusline shims).

**Views**
- **Plan**: where work is prepared, the inbox of briefs and the workflow editor.
- **Patches**: the main screen, every live patch as a row with its **step bar** (one box per step, the current one lit) and status. Open a patch for its terminals, the step view and the review.
- **History**: the timeline and replay of past runs.
- **Settings**: settings and first run.

_Avoid:_ Run view, Tracks view, pipeline, strip.

## Building Patchbay

Words for how Patchbay itself is built. They never appear in the product.

**Workstream**
One of the two parallel lines of work that build Patchbay, Engine and UI (D28), and the field of that name on the GitHub Projects board.
_Avoid:_ lane, stream.

**Decider**
The pure core of an aggregate (Patch, Account): `decide` turns a command into events or rejects it, `evolve` folds an event into state (D11). It never performs I/O; time and IDs arrive in commands.
Code: `Decider`. _Avoid:_ state machine, reducer, handler.

## Retired words

Never use these for Patchbay concepts: track, job, session (for a terminal), workspace (for a repo), attention item, node kind, work state, edge `max`, loop limit, stop gate, human / command / branch / switch / join steps, case, inbox item, agent spec, `gate`, `stalled`, `failure`, `collision`, `guarded`, `safe`, wire, strip, pipeline, `discard` (as an outcome or action), completed (for a patch), leg, chapter, act (for a sweep).
