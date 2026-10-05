---
name: ship
description: One command from a Patchbay issue to a PR. Plans the issue with the owner, then the ship-stages workflow runs build, qa, inspect and resolve as fresh agents in the issue's worktree; resolve opens the PR.
disable-model-invocation: true
argument-hint: "<issue-number>"
arguments: [issue]
---

# ship

Take issue #$issue from plan to PR. You plan with the owner here; the stages after that run unattended as fresh agents, so nothing reviews its own work.

## Steps

1. Look for the issue's worktree: `ls -d .worktrees/$issue-*`.
2. **No worktree, or no `.work/plan.md` in it:** follow `.claude/skills/plan/SKILL.md` for issue $issue up to writing `plan.md` (skip its last step). Start from `build`.
3. **`plan.md` exists:** show the owner its Goal and which handoffs exist in `.work/`. Ask where to start, recommending the stage after the newest handoff: none → `build`, `build.md` → `qa`, `qa.md` → `inspect`, `inspect.md` → `resolve`, `resolve.md` → `resolve`. Re-planning is also an option.
4. Launch the `ship-stages` workflow with args `{"issue": $issue, "worktree": "<absolute worktree path>", "from": "<stage>"}`.
5. Tell the owner it runs in the background and `/workflows` shows progress.
6. When it returns, relay the result: the PR URL, or the stage it stopped at, why, and what to do next. `/ship $issue` resumes.

## Never

- Run a stage yourself in this session: each stage gets a fresh agent.
- Launch the workflow before the owner has approved the plan.
