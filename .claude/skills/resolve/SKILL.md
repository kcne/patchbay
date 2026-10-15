---
name: resolve
description: Fix the findings in .work/qa.md and .work/inspect.md on a Patchbay issue branch, get lint and tests green, then push and open the PR. Last stage of /ship.
disable-model-invocation: true
---

# resolve

## Input

- The issue's worktree: the path you were given, or the current directory.
- `.work/plan.md`, `.work/build.md`, `.work/qa.md`, `.work/inspect.md`.
- plan.md's **Reference** holds the `ARCHITECTURE.md` rows and paragraphs the issue cites. `grep` `ARCHITECTURE.md` for a specific rule when you need one; never read the whole file.

## Steps

1. Commit qa's uncommitted tests as they are: `test(<crate>): edge cases from qa`.
2. For each case under qa's **Failing**: remove its `#[ignore = "qa: …"]`, fix the code until it passes, commit `fix(<crate>): <what>`.
3. For each inspect finding marked **blocking** or **fix-now**: fix it and commit `fix(<crate>): …` or `refactor(<crate>): …`. Small defects (wording, a typo, a missing doc line) are always fixed here, never left as notes. A **follow-up** goes into the PR's **Notes** with the issue or epic it belongs to; comment it on that issue only if the owner's plan says so. If a finding is wrong, leave it and say why in **Notes**.
   **Small gaps are fixed here, not left as notes.** Any qa known gap or inspect follow-up whose fix is small (about 30 lines or less, inside this issue's crates, no design question, no change to stored events or file formats) is fixed in this PR, test first: commit the failing test, then the fix. Only what needs a design decision, changes something stored, or is another issue's behaviour goes into **Known gaps** or **Notes**, each with the reason it couldn't be fixed now and the issue it belongs to.
4. Never edit, skip or weaken a test to make it pass.
5. `just lint` and `just test` must pass, and `grep -rn 'ignore = "qa:' crates tools` must find nothing.
6. Move the reports aside so the next round starts clean: `qa.md` → `qa-<n>.md`, `inspect.md` → `inspect-<n>.md` (next free `n`).
7. **Recheck rule.** If you changed production code to fix a qa failure, or your production-code changes total more than about 30 lines, nobody has reviewed that code yet. Push nothing, write the handoff, and report `recheck` with a scope:
   - `inspect` (only inspect reruns) when the production change is up to about 30 lines and what it changes is covered by qa's own failing tests, now passing.
   - `full` (qa and inspect rerun) when it is larger, or changes behaviour no qa test covers.
8. **One PR at a time.** `gh pr list --state open`. If another PR is open, push the branch, write the handoff, and report `blocked`: the PR to wait for.
9. `git push -u origin HEAD`, then `gh pr create`:
   - Title `<crate>: <behaviour>`, as in the issue.
   - Body: `Closes #<n>`; **What** in one to three lines; **Acceptance tests** and how each passes; **How to verify**; **Known gaps**: qa's known gaps, one line each; **Notes**: findings left unfixed and why, follow-ups; then a collapsed `<details><summary>Plan and review</summary>` block with `plan.md`'s Design notes and the qa and inspect findings, so they outlive the worktree. End with `🤖 Generated with [Claude Code](https://claude.com/claude-code)`.
10. Write the handoff and report the PR URL.

## Handoff

Write `.work/resolve.md` (overwrite):

```markdown
## What I did
## Decisions and why
## Known gaps
## For the next step
```

## Never

- Read `.work/logs/`: the runner's transcripts, for humans only. Hand over through the `.work/*.md` reports.
- Force-push or rewrite history.
- Widen scope beyond `plan.md` and the findings.
- Open a PR while another one is open, or with lint or tests red.
