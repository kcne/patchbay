---
name: resolve
description: Fix the findings in .work/qa.md and .work/inspect.md on a Patchbay issue branch, get lint and tests green, then push and open the PR. Last stage of /ship.
disable-model-invocation: true
---

# resolve

## Input

- The issue's worktree: the path you were given, or the current directory.
- `.work/plan.md`, `.work/build.md`, `.work/qa.md`, `.work/inspect.md`. A report that's missing has nothing to fix: the `ship` workflow has no qa, and `ship-light` has neither qa nor inspect, so there you get lint and tests green and open the PR.
- plan.md's **Reference** holds the `ARCHITECTURE.md` rows and paragraphs the issue cites. `grep` `ARCHITECTURE.md` for a specific rule when you need one; never read the whole file.

## The description

A person reads it to decide the merge, so it starts with what changes for them. Title `<crate>: <behaviour>`, as in the issue. The body, in this order:

1. `## What changes for you`: two to five short bullets about what a person sees or can do. No file or function names, no design-canvas shorthand.
2. `## How it works`: a mermaid diagram, only when the change alters a flow, a set of states, or who talks to whom. A layout or wording change gets none, heading included.
3. `## Check before merging`: what needs the person's decision, what nobody verified, older tests that were edited, size over budget; "Nothing" when there is nothing.
4. `## Try it`: the steps to see it, and the screenshot commands for a UI change.
5. **For reviewers**, folded in `<details>`: acceptance tests, findings, files, size, runs, tokens.

You write 1 and 2. `cargo xtask packet` prints 3 to 5: it works out the open findings, size, tests and gate itself, and copies from `.work/resolve.md` your `## Check before merging` list (only what it can't work out: decisions, and what nobody verified) and your `## Try it` steps.

Short sentences, everyday words, the words of `VOCABULARY.md`. That covers the open ledger lines too: they show outside the fold.

For example:

````markdown
## What changes for you

- A new patch starts from one box: write the brief, then adjust the chips under it.
- A running patch has a turning icon, so you can tell it from a waiting one.

## How it works

```mermaid
flowchart LR
  F[Follow up…] --> P{Pick}
  P -->|Session| S[One agent goes on]
  P -->|Workflow| W[The workflow's steps run]
```
````

## Steps

1. Commit qa's uncommitted tests as they are: `test(<crate>): edge cases from qa`.
2. For each case under qa's **Failing**: remove its `#[ignore = "qa: …"]`, fix the code until it passes, commit `fix(<crate>): <what>`.
3. **Every finding is fixed here unless it can't be.** Make a ledger of every item in `qa.md` (each **Failing** case, each **Known gap**, each **Manual** check) and in `inspect.md` (every finding, whatever its label: blocking, fix-now, follow-up, nit). Work through all of them, test first: commit the failing test (`test(<crate>): …`), then the fix (`fix(<crate>): …` or `refactor(<crate>): …`).
   - **Only three reasons let an item stay unfixed:** it needs a decision from the owner that the plan doesn't settle; it changes stored events or a file format (D25); or it is the behaviour of another issue, which you name. Write the reason and the issue next to it.
   - **Not reasons:** "hard to test", "needs a fake", "only seen by hand", "harmless", "matches the plan", "qa called it minor", "small". Build what the test needs: a seam over the I/O (a reader or writer passed in, a trait with a fake), a fixture that makes the failure real (a read-only folder, a directory as stdin, a file where a folder goes), or the `fake` feature of the adapter crate (D21).
   - **Look past the symptom.** Reproduce each gap before fixing it; when the cause is in a crate this issue's crates depend on (e.g. `pb-git` under `pb-daemon`), fix it there with its own test, as long as the PR stays within two crates. A cause in a third crate is a new issue; open it and name it.
   - **Manual checks you run yourself.** A TTY or interactive check is driven in a detached `tmux` session (`tmux new-session -d`, `send-keys`, `capture-pane`); a check that misbehaves becomes a finding with a test.
   - **A finding that is wrong** stays unfixed, with why in **Notes**.
   - Size alone never defers a fix: a large one goes through the recheck rule (step 7).
4. Never edit, skip or weaken a test to make it pass.
5. `just gate` must pass (CI runs the full suite on the PR), and `grep -rn 'ignore = "qa:' crates tools` must find nothing.
6. Move the reports aside so the next round starts clean: `qa.md` → `qa-<n>.md`, `inspect.md` → `inspect-<n>.md` (next free `n`).
7. **Recheck rule.** If you changed production code to fix a qa failure, or your production-code changes total more than about 30 lines, nobody has reviewed that code yet. Push nothing, write the handoff, and report `recheck` with a scope:
   - `inspect` (only inspect reruns) when the production change is up to about 30 lines and what it changes is covered by qa's own failing tests, now passing.
   - `full` (qa and inspect rerun) when it is larger, or changes behaviour no qa test covers.
8. **At most ten open PRs.** `gh pr list --state open`. If ten or more are open, push the branch, write the handoff, and report `blocked`: the PRs to wait for.
9. Write `.work/resolve.md` (see **Handoff**) now, then `cargo xtask packet <n> > .work/packet.md`: the review packet reads that file. Never write or edit its numbers yourself; an "unknown" stays.
10. `git push -u origin HEAD`, then `gh pr create`:
   - Title and body as in **The description**.
   - The body starts with `Closes #<n>`, and names no other issue number after close, fix or resolve in any form (`Fix: #232`, `fixes #232`): GitHub closes those too. Name other issues as `see #232` or `#232's`.
   - Then your **What changes for you** and **How it works**; then the contents of `.work/packet.md` as they are; then a collapsed `<details><summary>Plan and review</summary>` block with wrong findings and why, `plan.md`'s Design notes and the qa and inspect findings, so they outlive the worktree. End with `🤖 Generated with [Claude Code](https://claude.com/claude-code)`.
   - A UI PR (it changes `pb-ui`, `pb-term` or `pb-theme` views) runs `just shots <entry>...` for each gallery entry it touches and puts the command and the PNG files under `target/shots/`, dark and light, in **Try it**; it never leaves screenshots to the owner.
11. `gh pr checks <pr> --watch` must be green: it is the only run of the full suite. A red check is a finding: fix it test first and go through steps 5 to 7 again, then 9, before you push; put the new packet in the body (`gh pr edit <pr> -F <body file>`).
12. Run by Patchbay (`PATCHBAY_RUN` is set) with a `.work/autoship.md`: post it on the PR, `gh pr comment <pr> -F .work/autoship.md`.
13. Write the handoff and report the PR URL.

## Handoff

When `$PATCHBAY_HANDOFF` is set, the run is a Patchbay patch: write the same text to that file too, before you report. Patchbay reads only that file, and a run without it stops on a `no handoff` ask.

Write `.work/resolve.md` (overwrite):

```markdown
## What I did
## Findings ledger
## Check before merging
## Try it
## Decisions and why
## Known gaps
## For the next step
```

**Findings ledger** lists every item from step 3, one `- ` line each, earlier rounds' included (read the old `resolve.md` before you overwrite it): `- qa gap 2: stdin read error counts as EOF → fixed (a1b2c3d)` or `… → unfixed: changes a stored event (D25), #189`. With no items, write `none`. The lines go into the public PR body: no transcript text, no absolute paths. **Check before merging** is a `- ` list, or `none`; **Try it** is the steps. Both go into the PR body as written. **Known gaps** holds only the unfixed ones. Before you push, reread `qa.md` and `inspect.md` and check that each item is in the ledger.

## Never

- Run every command in the foreground. Never start a background job or use Monitor: a stage run ends with its turn and gets no notifications, so the stage would stop on a `no handoff` ask.
- Read `.work/logs/`: the runner's transcripts, for humans only. Hand over through the `.work/*.md` reports.
- Force-push or rewrite history.
- Widen scope beyond `plan.md` and the findings.
- Leave a finding as a note for any reason step 3 doesn't allow.
- Open a PR while another one is open, or with lint or tests red.
