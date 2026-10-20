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
2. Check the fit: one crate (two at most), one behaviour, about 400–1000 lines. If it doesn't fit, propose a split and stop.
3. Check the dependency rule: list every internal crate the change will use and confirm `tools/xtask/src/deps.rs` allows it.
4. Interview the owner, domain first. Before any question, explain in plain words how the behaviour works for a person using Patchbay: what happens, in what order, and what they see. Then:
   - **Domain edge cases.** Ask at least one "what happens when…" question about the behaviour itself (a run that ends twice, an answer that arrives late, a loop that recovers), not about the code.
   - **Open decisions.** For each decision the issue and `ARCHITECTURE.md` leave open, say before asking: what it means for the person using Patchbay; which later epics and issues it constrains; whether it lands in stored events or a file format (hard to undo, D25); the alternatives and their trade-offs. Then recommend one.
   - Use AskUserQuestion: one decision per question, 2–4 options, the recommended one first. Each option's description names its trade-off, not just what it is. Work out the next question from the answers.
   - When the owner accepts every recommendation without comment, ask once whether the trade-offs were clear; a silent yes is not a reviewed decision.
   No open decisions: still explain the behaviour and ask the edge-case question.
5. Summarize the goal, acceptance tests, design decisions and out of scope. Get the owner's explicit approval.
6. If the interview changed the spec, ask before updating the issue (`gh issue edit`). If it changed a decision, add a task to edit that row in `ARCHITECTURE.md`.
7. `just wt-new $issue` creates the worktree (or reuses it) and prints its absolute path.
8. Write `<worktree>/.work/plan.md` in the format below, at most about 8,000 characters: every stage reads it on every turn. Copy into **Reference**, word for word, only the sentences from the `ARCHITECTURE.md` rows and paragraphs the issue cites that constrain this issue's code; name the rest by decision or section, so a stage can `grep` them when it needs them.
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
## Domain
How the behaviour works for a person using Patchbay, in plain words; the domain edge cases asked about and their answers.
## Design notes
Decisions from the issue and the interview: the choice, the alternatives rejected, the trade-off, what later work it constrains, and whether it is stored (events, files).
## Tasks
Smallest steps in TDD order, one commit each.
## Out of scope
## Risks
## Reference
The sentences of the cited `ARCHITECTURE.md` rows and paragraphs that constrain this issue, word for word; the other citations by name only.
```

Use the names in `VOCABULARY.md` (Patch, Step, Edge, Run, Terminal, Lane, Handoff, Ask, Device, Harness…), never its retired words. Never propose `Manager`, `Handler` or `Util` types.

## Never

- Write production code or tests, commit, or push.
- Put tasks, risks or design notes on GitHub; the issue keeps only behaviour, spec and acceptance tests.
