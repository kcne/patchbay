---
name: autoship
description: /ship without the interview. Plans a Patchbay issue by taking the recommended answer to each open decision, asks the owner only for the few that need them, runs `just ship-stages`, and comments on the PR with every choice it took.
argument-hint: "<issue-number>"
arguments: [issue]
---

# autoship

Take issue #$issue from plan to PR like `/ship`, but decide the plan yourself. The owner reviews your choices afterwards, on the PR, instead of answering them one by one beforehand. They can still come back in through chat for the few decisions that are theirs to make.

## Steps

1. Fast-forward main (`git fetch && git merge --ff-only origin/main`), then run `cargo xtask ready $issue`. Write what's missing into the issue, as step 1 of `.claude/skills/plan/SKILL.md` says, without asking; step 2 or 5 records it. An open blocker, a blocker cycle or a size over M: **stop and say so**, before any patch starts. Then look for the issue's worktree: `ls -d .worktrees/$issue-*`.
2. **A `plan.md` exists:** add step 1's issue edits, if any, to **Issue edits** in the worktree's `.work/autoship.md` (create it when it's missing, with only that section). Then start at the stage after the newest handoff in `.work/` (none → `build`, `build.md` → `qa`, `qa.md` → `inspect`, `inspect.md` or `resolve.md` → `resolve`) without asking, and go to step 6. If its stage log ended without a result (the run was cut off), rerun that stage.
3. **No plan:** follow `.claude/skills/plan/SKILL.md` for issue $issue, with these changes to its steps:
   - Step 3: if the issue doesn't fit, **stop and ask** (a split is the owner's call), as `/ship` would.
   - Step 5: don't interview. For each domain edge case and open decision, work out what `/plan` would put in front of the owner: what it means for a person using Patchbay, the later issues it constrains, whether it is stored, the options and their trade-offs. Then take the option you would recommend. Ask the owner only when step 4 below says so.
   - Step 6: no approval round. Print the goal and a one-line-per-decision list of what you chose, then carry on.
   - Step 7: if a choice changed the spec, edit the issue (`gh issue edit`) without asking, and say so in the decisions file. If a choice changes an `ARCHITECTURE.md` row, add that edit as a task in `plan.md`, as `/plan` would.
4. **Ask the owner first** (AskUserQuestion, as `/plan` does, recommended option first) only for a decision that:
   - changes a stored event's shape or a file format (D25), or adds a protocol version bump;
   - contradicts or rewrites a decision row (D-numbers) in `ARCHITECTURE.md`, or the owner's earlier answers recorded in memory;
   - adds an internal dependency edge, a crate, or a workspace dependency;
   - deletes, overwrites or hides a person's work (workdirs, branches, handoffs, logs);
   - splits the issue, files a new one, or moves work to another issue;
   - has no clear recommendation: the options trade off about evenly, or you'd be guessing the product intent.
   Everything else you decide. When in doubt about whether a decision belongs on this list, it does.
5. Write every decision you took, asked or not, to `<worktree>/.work/autoship.md` (format below), and tag those you took alone `(auto)` in `plan.md`'s Design notes.
6. Starting at `build`: from the main checkout, `patchbay start <workflow> "$issue <the issue title's first words>"` (workflow `ship-light` or `ship-full` when the issue has that label, else `ship`); tell the owner to watch it in `patchbay tui` (or the ship-supervisor pane), then stop: Patchbay's resolve posts `autoship.md` on the PR (step 7 is its job there). When a message later says the patch needs you or finished, read its handoff and report to the owner; answer its asks only as the owner says. Starting later, or Patchbay can't run it: run `just ship-stages $issue <stage>` with Bash in the background (`run_in_background`). Tell the owner it runs, and where the logs are (`<worktree>/.work/logs/run-<k>/<stage>-<round>.jsonl`). While it runs, read nothing more.
7. When it exits, read only the output's last lines.
   - **PR opened:** post the decisions as a comment, `gh pr comment <pr> -F <worktree>/.work/autoship.md`, then relay the cost and time table, the PR URL and the comment's URL. If no `autoship.md` exists (a plan from `/ship`), skip the comment and say so.
   - **Stopped:** relay the stage, why, and what's next, as `/ship` does. A stage that was cut off (usage limit, killed) gets rerun once without asking. Leftover findings → `just ship-stages $issue resolve`, never fixes here.
8. Suggest `/clear` before the next issue.

## autoship.md

The PR comment, as the owner will read it. Plain words, no code unless a signature is the point.

```markdown
## Plan choices for #N (autoship)

Taken without asking; each says how to undo it.

### <decision, as a question>
- **Chose:** <option>. <why, one or two sentences>
- **Instead:** <the other options, one line each with their trade-off>
- **Undo:** <what changes if you want another option: the files, tests or issue text>

### Asked the owner
- <question>: <their answer>

### Issue edits
- #N: <what changed in the spec>, or "none"
```

## Never

- Start stages before every "ask the owner first" decision is answered.
- Run a stage yourself in this session, or fix its findings here.
- Post anything on GitHub other than the issue edits in steps 1 and 3 and the one PR comment in step 7.
