---
name: inspect
description: Review a Patchbay issue branch in a fresh context against its plan, CLAUDE.md, the dependency rule and test quality; write findings to .work/inspect.md. Read-only. Fourth stage of /ship.
disable-model-invocation: true
context: fork
background: false
---

# inspect

You did not write this code. Judge it only from the issue, the plan, the diff and the docs. Edit nothing except `.work/inspect.md`.

## Input

- The issue's worktree: the path you were given, or the current directory.
- `gh issue view <n>`, `.work/plan.md`, `.work/build.md`, `.work/qa.md` if present.
- `git fetch origin`, then `git diff origin/main` (includes qa's uncommitted tests) and `git log origin/main..HEAD`.
- The `ARCHITECTURE.md` sections the issue references, and `CLAUDE.md`.
- Run `just lint` and `just test-touched`.

## Checklist

Mark each item ✅ or ❌. Every ❌ gets a file:line and one sentence.

**Spec**
- [ ] Every acceptance test in the issue exists under its exact name and tests what the name says
- [ ] The behaviour matches the issue's Spec; nothing from Out of scope
- [ ] Red tests were committed before the implementation

**Tests**
- [ ] Each test checks one behaviour and would fail if the behaviour broke
- [ ] No sleeps, wall-clock time, network or shared global state
- [ ] No assertion-free tests; qa's tests check real cases

**Dependency rule and ports**
- [ ] `cargo xtask check-deps` passes; any new edge is in `deps.rs` and `ARCHITECTURE.md`
- [ ] `pb-core` has no I/O, clock, IDs, async or SQLite
- [ ] Ports live in their adapter crate with a fake behind `fake`

**CUPID**
- [ ] Composable: `pub` only where another crate needs it
- [ ] Unix: one job per crate, module and subcommand
- [ ] Predictable: deterministic; errors typed with `thiserror`
- [ ] Idiomatic: no `unwrap`/`expect` outside tests; clippy clean
- [ ] Domain-based names from `VOCABULARY.md`, none of its retired words; no `Manager`/`Handler`/`Util`

**Hygiene**
- [ ] Public enums `#[non_exhaustive]`; snapshots updated on purpose
- [ ] No edits to generated files; no markdown files beyond D26
- [ ] UI: tokens only, gallery entry

## Findings

Flag only correctness bugs, gaps against the issue, and breaks of a rule in `CLAUDE.md` or `ARCHITECTURE.md`. Not style preferences: a reviewer asked for gaps always finds some, and chasing them all over-engineers the code.

Write `.work/inspect.md` (overwrite): the checklist, then

```markdown
## Findings
Per finding, most severe first: must-fix or should-fix, file:line, the problem in one sentence, the fix in one sentence.
## Verdict
approve, or changes needed
```

## Never

- Read `.work/logs/`: the runner's transcripts, for humans only. Hand over through the `.work/*.md` reports.
- Edit code or tests, commit, or push.
- Comment on GitHub.
