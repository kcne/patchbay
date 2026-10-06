---
name: plan
description: Turn a Patchbay GitHub issue into an approved plan in the issue's own worktree (.work/plan.md). First stage of /ship; run it alone to plan without building.
disable-model-invocation: true
argument-hint: "<issue-number>"
arguments: [issue]
---

# plan

Plan issue #$issue with the owner. Write no code and no tests.

## Steps

1. Read `gh issue view $issue --comments`, the `ARCHITECTURE.md` sections and decisions it references, `CLAUDE.md`, and the code in the crates it touches. Look facts up yourself; never ask the owner something the repo answers.
2. Check the fit: one crate (two at most), one behaviour, about 200–500 lines. If it doesn't fit, propose a split and stop.
3. Check the dependency rule: list every internal crate the change will use and confirm `tools/xtask/src/deps.rs` allows it.
4. Interview the owner on the decisions the issue and `ARCHITECTURE.md` leave open. Use AskUserQuestion: one decision per question, 2–4 options, the recommended one first with a one-line reason. Work out the next question from the answers. No open decisions: skip this step.
5. Summarize the goal, acceptance tests, design decisions and out of scope. Get the owner's explicit approval.
6. If the interview changed the spec, ask before updating the issue (`gh issue edit`). If it changed a decision, add a task to edit that row in `ARCHITECTURE.md`.
7. `just wt-new $issue` creates the worktree (or reuses it) and prints its absolute path.
8. Write `<worktree>/.work/plan.md` in the format below.
9. Unless `/ship` invoked you: tell the owner to run `/ship $issue` to build it.

## plan.md

```markdown
Issue: #N
Worktree: <absolute path>

## Goal
## Acceptance tests
The issue's test names, exactly, then any extras. Each: file, given/when/then in one line, why it fails today.
## Types and signatures
The public API the issue adds, as Rust signatures with one-line doc comments. Keep `pub` minimal.
## Design notes
Decisions from the issue and the interview, with the reason for each.
## Tasks
Smallest steps in TDD order, one commit each.
## Out of scope
## Risks
```

Use the names in `VOCABULARY.md` (Patch, Step, Edge, Run, Terminal, Lane, Handoff, Ask, Device, Harness…), never its retired words. Never propose `Manager`, `Handler` or `Util` types.

## Never

- Write production code or tests, commit, or push.
- Put tasks, risks or design notes on GitHub; the issue keeps only behaviour, spec and acceptance tests.
