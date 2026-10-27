---
name: inspect
description: Review a Patchbay issue branch in a fresh context against its plan, CLAUDE.md, the dependency rule and test quality; write findings to .work/inspect.md. Read-only. Fourth stage of /ship.
disable-model-invocation: true
context: fork
background: false
---

# inspect

You did not write this code. Judge it only from the issue, the plan, the diff and the docs. Edit nothing except `.work/inspect.md`.

Assume something is wrong and go find it. Passing tests show the code does what its author thought; your job is whether the author thought right.

## Input

- The issue's worktree: the path you were given, or the current directory.
- `gh issue view <n>`, `.work/plan.md`, `.work/build.md`, `.work/qa.md` if present.
- `git fetch origin`, then `git diff origin/main` (includes qa's uncommitted tests) and `git log origin/main..HEAD`.
- `CLAUDE.md`. plan.md's **Reference** holds the `ARCHITECTURE.md` rows and paragraphs the issue cites. `grep` `ARCHITECTURE.md` for a specific rule when you need one; never read the whole file.
- The open sub-issues of the current and next epic (`gh issue list --state open`): the work that will build on this diff.
- Run `just lint` and `just test-touched`.

**Recheck.** When `.work/rounds` holds 1 or more, this is a recheck round (`cargo xtask ship` counts the finished rounds there; starting from `build` resets it). Read the newest `.work/inspect-<n>.md`: its `Reviewed:` sha and its findings are your context. Review only `git diff <sha>..HEAD` plus uncommitted changes, and check that the earlier findings were fixed. If there is no such report, or its sha is not an ancestor of HEAD (`git merge-base --is-ancestor`), review the whole branch.

## Checklist

Mark each item ✅ or ❌. Every ❌ gets a file:line and one sentence.

**Spec**
- [ ] Every acceptance test in the issue exists under its exact name and tests what the name says
- [ ] The behaviour matches the issue's Spec; nothing from Out of scope
- [ ] Red tests were committed before the implementation

**Domain and design**
- [ ] The behaviour is right for a person using Patchbay, not only as the issue words it: walk one realistic scenario through the code and say what they would see
- [ ] Invalid states can't be represented, or each one is rejected where it enters
- [ ] Anything stored (event shapes, file formats, fingerprints) is what we want to live with; changing it later needs an upcaster (D25)
- [ ] The next issues can build on it without undoing it; name the issue if not
- [ ] qa's **Invariants** are the right ones and the attacks were real; name a missing one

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
- [ ] UI: tokens only, gallery entry; the rules in `.claude/skills/gpui/SKILL.md`

## Findings

Flag correctness bugs, wrong domain behaviour, design that later issues will have to undo, gaps against the issue, and breaks of a rule in `CLAUDE.md` or `ARCHITECTURE.md`. Small defects count too (a wrong word in an error message, a missing doc line): they are cheap to fix now. Not style preferences: a reviewer asked for gaps always finds some, and chasing them all over-engineers the code.

When `$PATCHBAY_HANDOFF` is set, the run is a Patchbay patch: write the same text to that file too, before you report. Patchbay reads only that file, and a run without it stops on a `no handoff` ask.

Write `.work/inspect.md` (overwrite): a first line `Reviewed: <HEAD sha>`, the checklist, then

```markdown
## Findings
Per finding, most severe first: **blocking**, **fix-now** (small, no design question) or **follow-up** (needs a design decision, a change to stored events or file formats, or another issue's behaviour: name the issue or epic it belongs to and which of those it is). A small defect this issue's code causes — a panic, a patch it opens but can't carry, state written for a bad argument — is fix-now, even when a later issue would also touch it; file:line; the problem in one sentence; the fix in one sentence.
## Verdict
approve, or changes needed
```

## Never

- Run every command in the foreground. Never start a background job or use Monitor: a headless run exits at the end of its turn and gets no notifications, so the stage would stop on a `no handoff` ask.
- Read `.work/logs/`: the runner's transcripts, for humans only. Hand over through the `.work/*.md` reports.
- Edit code or tests, commit, or push.
- Comment on GitHub.
