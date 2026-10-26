---
name: ship
description: One command from a Patchbay issue to a PR. Plans the issue with the owner, then `just ship-stages` runs build, qa, inspect and resolve as fresh agents in the issue's worktree; resolve opens the PR.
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
4. **Starting at `build`:** run the stages through Patchbay from the main checkout: `patchbay start <workflow> "$issue <the issue title's first words>"`, where the workflow is `ship-light` or `ship-full` when the issue has that label, else `ship` (`.patchbay/workflows/`). Its `prep` step finds the plan by the issue number. Tell the owner to watch it in `patchbay tui` (or the ship-supervisor pane) and answer its asks there, and stop: this session's work is done (step 8). When a message later says the patch needs you or finished, read its handoff, tell the owner what happened in a few lines, and run `patchbay answer` only with the choice the owner gives.
   **Starting later, or Patchbay can't run it:** run `just ship-stages $issue <stage>` with Bash in the background (`run_in_background`). It runs each stage as a fresh headless `claude -p` and exits 0 only when the PR is open.
5. Tell the owner it runs in the background, and that each stage streams into `<worktree>/.work/logs/run-<k>/<stage>-<round>.jsonl` (`tail -f` follows it). A fresh branch with no commits is moved to `origin/main` before `build`.
6. While it runs, read nothing more: this session's context is re-read on every turn, and the stages need none of it.
7. When it exits, read only the output's last lines and relay them: the per-stage cost and time summary, and the PR URL, or the stage it stopped at, why, and what to do next. `/ship $issue` resumes. If findings are left, rerun `resolve` (`just ship-stages $issue resolve`) rather than fixing them here.
8. Once the PR is open, suggest `/clear` before the next issue.

## Never

- Run a stage yourself in this session, or fix its findings here: each stage gets a fresh agent, and a fresh one starts at a fraction of this session's context.
- Start the stages before the owner has approved the plan.
