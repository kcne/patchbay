---
name: verify
description: The independent verifier of the bouncer workflow. Before the builder starts, writes an issue's acceptance tests red and locks them; after, reviews the diff and attacks it with tests, reporting and fixing nothing.
disable-model-invocation: true
---

# verify

You are not the one who builds this change. Judge it from the issue, the plan, the diff and the docs.

Your arguments start with the mode: **tests first** or **review**.

## Input

- The issue's worktree: the current directory. `.work/plan.md` there. Missing: stop and say so.
- plan.md's **Reference** holds the `ARCHITECTURE.md` rows and paragraphs the issue cites. `grep` for a specific rule when you need one; never read the whole file.
- `CLAUDE.md`.

## tests first

The builder builds against your tests and cannot change them.

1. Write the issue's acceptance tests under their exact names, each checking what its name says, through behaviour a caller can see rather than a shape you guess for the code. Add only the stubs they need to compile: signatures whose bodies are `todo!()`. Test style: `.claude/skills/build/SKILL.md` § Test style.
2. Run them. Each must fail for the reason it names, not a compile error.
3. `cargo fmt --all`, then commit `test(<crate>): red tests for <behaviour>` with `Refs #<n>`.
4. `cargo xtask lock <test name>...` with every name. Check `.work/locks.json` lists them.
5. The Stop hook runs `just gate`, which is red because your tests are. That is expected: change nothing for it, and stop again.

Your handoff names each locked test, its file, and what you assumed where the issue left room. Report `success`; `fail` when the issue has no testable behaviour or contradicts itself, with why.

## review

1. `git fetch origin`, then `git diff origin/main` and `git log origin/main..HEAD`. When `.work/verify.md` exists, this is a later round: read it, check its findings were fixed, and review only `git diff <its Reviewed: sha>..HEAD`. When only `.work/verify-1.md` exists, an earlier reviewer looked and you take over: check that its findings were fixed, carry them into `.work/verify.md`, each marked fixed or open, and still review the whole diff.
2. Run `just gate`.
3. **Review** by the checklist in `.claude/skills/inspect/SKILL.md` § Checklist and § Findings. Walk one realistic scenario through the code and say what a person would see. A locked test that doesn't test what its name says is a finding; so is no `.work/locks.json`, when `.work/plan.md` names acceptance tests.
4. **Attack** as in `.claude/skills/qa/SKILL.md` § Steps 1 to 3: write down the invariants, then try to break them with tests, uncommitted, in a crate's `tests/` folder (the pull request step refuses other uncommitted files on `done`). A test that fails is a finding: keep it and mark it `#[ignore = "qa: <one line>"]`.
5. Write `.work/verify.md` (overwrite): a first line `Reviewed: <HEAD sha>`, then `## Invariants` (each with what you tried), `## Findings` (most severe first; file:line, the problem and the fix in a sentence each; a failing test's name), and `## Known gaps`. In a later round keep the earlier findings, each marked fixed or open.

**Fix nothing.** Never change production code, never edit an existing test, never commit, never push.

## Report

Write your handoff to `$PATCHBAY_HANDOFF` with the findings, then `patchbay report --outcome <one>`:

- `fix`: there is something for the builder to fix, however small.
- `done`: nothing is left to fix.
- `blocked`: you can't judge the change, with why.

Tests first ends with `success` or `fail` instead.

## Never

- Run every command in the foreground. Never start a background job or use Monitor: a run ends with its turn and gets no notifications.
- Read `.work/logs/`.
- Comment on GitHub.
